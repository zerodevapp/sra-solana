# SRA on Solana — Before You Audit

This document orients a security auditor to the `sra-solana` codebase. It describes what the system does, how the on-chain programs are structured, the trust model, the invariants the design leans on, and where to focus review effort. It is self-contained: you should not need any external design docs to start.

> This document is the authoritative audit walkthrough. The repository `README.md` is the matching build/run guide; use the source tree and generated IDLs to resolve any later drift. The passive source trigger, both source adapters, owner recovery from the source SRA vault, the destination lifecycle, fees, and the action-execution engine are implemented.

---

## 1. What the system is

An **SRA** is a deterministic, address-committed smart account that moves tokens between Solana and EVM chains through allow-listed bridge adapters and, on arrival, runs a fixed set of pre-committed actions.

The defining property: an SRA's routing policy (and, on the destination side, its action list) is **hashed into the account's PDA address at creation**. Because the address commits to the policy, no relayer, keeper, or bridge can redirect funds or alter the action list at runtime — doing so would require a different address that the user never funded.

There are two independent flows:

- **Source (Solana → EVM):** tokens accumulate passively in an SRA-owned vault. The configured initiator submits a two-instruction transaction that validates the immutable routing policy, collects the protocol fee, hands net tokens to an allow-listed Across or CCTP v2 adapter, and executes that adapter's deposit. The owner does not sign each trigger. The EVM side then fills and executes.
- **Destination (EVM → Solana):** an Across fill or a CCTP v2 mint delivers tokens into a route's vault; the matching adapter attests the delivery on-chain, the handler settles it, and an optional action engine runs the committed actions (transfers / verified swaps). An EVM-to-Solana CCTP burn may use a zero destination caller for permissionless receipt or bind that caller to the route owner.

This repo is the Solana counterpart to the EVM SRA contracts in the sibling `sra-stx/` tree. The EVM contracts require no changes to interoperate.

---

## 2. Programs, crates, and audit scope

| Unit | Kind | In audit scope? | Responsibility |
| --- | --- | --- | --- |
| `programs/sra-handler` | On-chain program | **Yes — primary** | Bridge- and target-agnostic. Source passive-vault authorization + policy validation + fee + custody handoff + routing event; destination fill settlement, action execution, recovery; fee administration. |
| `programs/sra-across-adapter` | On-chain program | **Yes — primary** | Across-specific. Source: build the Across `deposit_now` call (empty message envelope) and CPI into Across. Destination: read the Across fill-status account and mint a `VerifiedFill` attestation. |
| `programs/sra-cctp-adapter` | On-chain program | **Yes — primary** | CCTP v2-specific. Source: validate the asset, domain, finality and delivery quote before burning native USDC. Destination: receive through Circle and record the measured credit atomically, or let the owner verify a separately received mint. |
| `crates/sra-common` | Shared library crate | **Yes** | PDA seeds, shared account and trigger-wire types, constants, errors, the `u256_from_u64` EVM wire-word helper, fee/slippage math, and the signed-quote message layout. Compiled into the handler and adapters. |
| `programs/mock-cctp` | Test-only program | **No — out of scope** | Minimal CCTP v2 stand-in used by LiteSVM source tests. |
| `programs/mock-spoke-pool` | Test-only program | **No — out of scope** | Minimal Across SVM SpokePool stand-in used by LiteSVM/Surfpool tests. |
| `programs/mock-swap` | Test-only program | **No — out of scope** | Generic swap target used to exercise the verified-CPI engine in tests. |

`sra-common`'s `declare_id!` is intentionally set to **the handler's program ID** (`GqGS…51Pk`). This is not a bug: the handler-owned `#[account]` types live in `sra-common`, and Anchor's owner check derives from `declare_id!`, so both crate and program must agree on the owning program. Each adapter defines its own ID.

**Current program identities (the handler and CCTP adapter are deployed for controlled mainnet canary testing; the Across adapter is not deployed):**

```
sra_handler         GqGSLQKCfuz672dmsNuCusgdwzRubm5iFQ6LbGki51Pk
sra_across_adapter  8Fb9Mk2PLcpMjBxd8RWa7TUNMDL2GevMuVEzAbK7YGyU
sra_cctp_adapter    HBfktmY2oiAmP1m6baQAy9ACJ9uKuyTFyJtHdVYRBL4
```

**The deployed handler program is intended to be immutable (upgrade authority burned) at launch.** The current canary deployment retains its upgrade authority. Source and destination instructions live in a single binary so no new instructions can be added after the production freeze; review the launch target with the assumption that nothing is patchable post-deploy.

---

## 3. End-to-end flows

### 3.1 Source: Solana → EVM

One atomic native-v1 transaction contains handler `trigger` followed immediately by one adapter instruction. It uses inline account addresses and explicit `TransactionConfig` resource limits. The fee-disabled CCTP source transaction is 1,478 serialized bytes with 28 addresses, within the v1 limits without an Address Lookup Table.

1. **`trigger` (handler)**
   - Require the SRA to be active and the signer to equal the owner-configured `initiator`; the owner is not a per-deposit signer.
   - Read the immutable route from `SraConfig.handler_data`, require the caller-supplied route fields to match it, verify the chosen adapter is executable and in `allowed_adapters`, and require the enabled address-book entry derived from the stored root, chain, and token.
   - Recompute the protocol fee and assert it equals the caller-attested amount.
   - Enforce the decimal-normalized slippage floor against the **net amount after the protocol fee**.
   - Transfer the fee from the pre-funded SRA vault to the fee recipient, then transfer the net amount from the SRA vault to adapter custody; both transfers are signed by the SRA PDA.
   - Advance the single `SraConfig.deposit_nonce`, shared across source mints and adapters, and emit `DepositTriggered`.
   - **Pin the next instruction:** via the Instructions sysvar, assert the following instruction targets the chosen adapter and has the exact instruction-data hash committed in `TriggerArgs`. Neither instruction can execute alone.

2. **One source adapter instruction**
   - Both adapters pin the previous instruction to handler `trigger`, including handler account slots, the adapter instruction-data hash, and recomputation of the adapter params from the attested `PrepareParams`.
   - **`execute_deposit_across`:** build the Across `deposit_now` args — the bytes32 routing fields pass through unchanged and the bridged `message` is **empty** — derive the Across delegate PDA, approve custody, and CPI Across `deposit_now`. Timing floors require `fill_deadline_offset ≥ 300s` and `exclusivity_period ≤ fill_deadline_offset`.
   - **`execute_deposit_cctp`:** require Solana USDC, native USDC on the selected destination, six target decimals, finality 1000 or 2000, and `net_input_amount - max_fee ≥ output_amount`. The adapter takes the same read-only address-book entry as `trigger`, then burns the net amount through `deposit_for_burn`.

Result: tokens enter the selected bridge and the EVM target flow continues. If the adapter instruction fails, the entire transaction rolls back, including fees, vault transfers, and nonce advancement. If funds have reached an adapter custody account and remain there, that adapter's owner-signed `recover_stuck_custody` can return them. The SRA owner can withdraw funds still in the source vault through `recover_source_vault`.

### 3.2 Destination: EVM → Solana

**Setup (owner-gated, once per route):**

- `create_route` — commit the immutable route identity (owner, source chain, expected mint, **action config**, and the initial adapter/executor allowlists), all folded into the route PDA's `route_config_hash` seed; initialize the route vault and execution vault ATAs and their authority PDAs.
- `manage_route` — mutate only the *policy* fields: `paused`, `allowed_adapters`, `allowed_executors`. The action config and identity fields are immutable.

**Fill lifecycle (deterministic; parts are permissionless):**

1. Across fills output tokens into the route vault ATA. For CCTP, `receive_cctp_mint` invokes Circle and records the route vault credit in the same instruction. A zero-caller burn may also be received directly through Circle first.
2. **`verify_across_fill` (Across adapter, permissionless)** — read the Across `FillStatusAccount` at its pinned PDA, confirm `Filled`, require that the fill amount is unambiguous at verification time, re-derive the relay hash from supplied relay data, cross-check recipient = route / output token = expected mint / origin chain = source chain, and mint a `VerifiedFill` PDA (`init` → replay-once). After the deadline and closure of the status account, `verify_across_fill_after_close` instead requires the route owner's signature.

   **`receive_cctp_mint` (CCTP adapter, permissionless for zero-caller burns)** — invoke Circle with the exact message and attestation, measure the route vault increase, and create the nonce-keyed `VerifiedFill` atomically. The adapter forwards a transaction signer as Circle’s caller: any signer can receive a zero-caller burn, while an owner-bound burn requires the owner’s signature. The owner can receive directly through Circle if the adapter rejects an owner-bound burn.

   **`verify_cctp_mint` (CCTP adapter, route owner signs)** — for a mint received separately, re-verify the attestation against Circle’s current signer set and require its used nonce. The owner must use the executed message because the nonce account records neither its fee nor its bytes. If verification is impossible, `recover_unverified_fill` returns an explicit amount to an owner-controlled token account and retires the fill ID without running actions.
3. **`finalize_fill` (handler, permissionless)** — require `!paused`; require the `VerifiedFill`'s owning program is in `allowed_adapters`; deserialize and re-validate every field; move the full verified amount route vault → execution vault (execution authority PDA signs); `init` a `FillReceipt` replay marker with status `Finalized`. **No fee is taken here** — fees are source-side only.
4. **`execute_actions` (handler, permissionless but executor-gated)** — require an executor in `allowed_executors` and `!paused`; run the committed `action_config` (hash-verified against the route). Two-pass: a missing committed recipient, scratch, or output token account hard-rejects and leaves the receipt `Finalized` for any listed executor to retry. A frozen account or an account no longer controlled by the committed recipient or route owner soft-fails to `ActionsFailed` for owner recovery. A CPI revert or `min_out` shortfall hard-fails the whole transaction. Success → `ActionsSucceeded`. Executors should prepend idempotent associated-token-account creation for absent committed accounts in the same transaction when the transaction fits the packet limit, using each mint's token program. Routes near the packet limit need account creation in an earlier transaction, followed by an executor retry.

**State machine (`ExecutionStatus` on `FillReceipt`):**

```
Finalized ──execute_actions──▶ ActionsSucceeded   (terminal)
    │                └────────▶ ActionsFailed
    │                                │
    │                    ┌───────────┴───────────┐
    │            retry_actions              recover_funds
    │            (owner)                    (owner)
    │                │                          │
    │                ▼                          ▼
    │          ActionsSucceeded            Recovered (terminal)
    │
    └──recover_funds (owner)──▶ Recovered (terminal)
```

Every non-terminal state has an owner-driven exit; the `FillReceipt` is never closeable, so a fill can never be replayed.

---

## 4. Instruction inventory and authorization

The authorization column is the single most important thing to verify against the code. "Permissionless" means anyone can submit but the effect is fully constrained by on-chain checks.

### 4.1 Source (handler)

| Instruction | Who may call | Enforced checks |
| --- | --- | --- |
| `initialize_address_book_root` | Owner (signs) | Owner recorded as root owner (immutable). |
| `set_address_book_entry` | Owner (signs); payer may differ | `root.owner == owner`; `target_token != [0;32]`. |
| `initialize_sra` | Owner (signs); payer may differ | Immutable route policy and owner are committed to the SRA PDA; configured initiator must be nonzero; initial source vault is created. |
| `manage_sra` | Owner (signs, `has_one`) | Replaces the initiator and toggles `active`; immutable routing fields and nonce are unchanged. |
| `recover_source_vault` | Owner (signs, `has_one`) | Transfers a legacy SPL source vault balance to the owner's token account. |
| `trigger` | Configured initiator (signs); fee payer may differ; owner need not sign | `active`; initiator equality; sufficient passive vault balance; stored route equality; executable allow-listed adapter; enabled address-book entry; paired-adapter data hash; recomputed fee; net-input slippage floor; checked per-SRA nonce increment. |

### 4.2 Destination (handler)

| Instruction | Who may call | Enforced checks |
| --- | --- | --- |
| `create_route` | Owner (signs) | `route_config_hash` recomputed and matched; action config validated (bounds; combined bps exactly 100%; VerifiedCpi input mint equals the route mint; oracle min-out refused); adapter/executor lists distinct and bounded. |
| `manage_route` | Owner (signs, `has_one`) | Mutates only `paused` / adapters / executors. |
| `finalize_fill` | **Permissionless** (caller pays rent) | `!paused`; `verified_fill` owner ∈ `allowed_adapters`; PDA pin `["verified_fill", adapter, fill_id]`; full field re-validation; `FillReceipt` `init` (replay-once). |
| `execute_actions` | **Permissionless**, but executor must be in `allowed_executors` | `!paused`; receipt status `Finalized`; per-action account/ATA pinning; VerifiedCpi program loader-owned + executable + pinned; signed-quote verification. |
| `retry_actions` | Owner (signs, `has_one`) | Receipt status `ActionsFailed`; identical execution path to `execute_actions`. |
| `recover_funds` | Owner (signs, `has_one`) | Receipt status ∈ {`Finalized`, `ActionsFailed`}; transfers that receipt's amount from the execution vault to the owner ATA; status → `Recovered`. |
| `recover_route_token` | Owner (signs, `has_one`) | Returns a route-PDA-controlled token balance of a mint other than the route's expected mint to the owner's ATA. Supports legacy SPL Token and Token-2022. |
| `recover_route_sol` | Owner (signs, `has_one`) | Returns SOL above the route PDA's rent minimum. |
| `recover_unverified_fill` | Owner (signs, `has_one`) | Transfers an explicit route-mint amount to an owner-controlled token account; initializes that fill ID's receipt as terminal `Recovered`. |

### 4.3 Fee administration (handler, shared)

All gated by the `FeeConfig` **admin** (single key, transferable via a two-step `set_pending_admin` → `accept_admin`).

| Instruction | Effect |
| --- | --- |
| `initialize_fee_config` | One-time create of the global `FeeConfig` PDA with a fee recipient. `Pubkey::default()` recipient disables all fees. **First caller becomes admin — see §12.** |
| `set_fee_recipient` | Change recipient (default = fees off globally). |
| `set_protocol_fee` / `remove_protocol_fee` | Create/close the single global `ProtocolFeeConfig` (`default_fee_bps ≤ 1000`, `allow_override` + `allow_sponsored` flags). |
| `set_asset_fee_tier` / `remove_asset_fee_tier` | Create/close a per-mint tier `(threshold, below_bps, above_or_equal_bps)`, each ≤ 1000 bps. |
| `set_pending_admin` / `accept_admin` | Two-step admin handoff. |

### 4.4 Source and destination adapters

| Instruction | Who may call | Purpose / checks |
| --- | --- | --- |
| `execute_deposit_across` | Bound to the paired handler instruction | Mutual instruction attestation; Across timing floors; approve custody; CPI Across `deposit_now`. |
| `execute_deposit_cctp` | Bound to the paired handler instruction | Mutual instruction attestation; native USDC on both chains and six target decimals; supported domain and finality; worst-case CCTP fee quote; CPI CCTP `deposit_for_burn`. |
| `recover_stuck_custody` (both source adapters) | SRA owner (signs) | Refund that adapter's stranded legacy SPL custody ATA to the owner; this does not withdraw the source SRA vault. |
| `verify_across_fill` | **Permissionless** | Read Across fill status (must be `Filled`); reject ambiguous slow-fill amounts; re-derive relay hash; cross-check all routing fields and chain ID; mint `VerifiedFill` PDA. |
| `verify_across_fill_after_close` | Route owner (signs) | After `fill_deadline`, require the canonical status PDA to be System-owned and empty; revalidate the relay and route before minting the ordinary `VerifiedFill`. |
| `receive_cctp_mint` | Any signer for a zero-caller burn; the named caller otherwise | Invoke Circle, measure the route-vault credit, and create the nonce-keyed `VerifiedFill` in one instruction. |
| `verify_cctp_mint` | Route owner (signs as payer) | For an already received mint, re-verify the attestation against Circle's live signers and used nonce; check the route, mint, chain, and fee fields before creating `VerifiedFill`. The owner chooses the executed message because the nonce does not bind its bytes. |

---

## 5. Account and PDA model

Every stateful account below is a PDA owned by the handler program unless noted. Token vaults are Associated Token Accounts whose *authority* is a handler PDA.

### 5.1 Source-side (handler-owned)

| Account | Seeds | Mutated by | Notes |
| --- | --- | --- | --- |
| `SraConfig` | `["sra", owner, config_hash, salt]` | `initialize_sra`, `manage_sra`, `trigger` | Immutable: owner, `final_handler`, `handler_data`, salt, bump. Mutable: initiator, active flag, and shared `deposit_nonce`. |
| Address book root | owner-scoped root account | `initialize_address_book_root` (owner set once) | Namespace for entries. |
| `AddressBookEntry` | `["address_book", root, source_mint, target_chain_id, target_token]` | `set_address_book_entry` | Enable/disable + `target_decimals`. |
| SRA vault (ATA) | ATA of `SraConfig` for each source mint | Passive token transfers (in), `trigger` and `recover_source_vault` (out) | Pre-funded source custody. |

### 5.2 Destination-side (handler-owned)

| Account | Seeds | Mutated by | Notes |
| --- | --- | --- | --- |
| `SolanaSraRoute` | `["sra_route", owner, route_config_hash, salt]` | `manage_route` (policy fields only) | Immutable identity incl. `expected_mint`, `source_chain_id`, `action_config`; mutable `paused` / adapters / executors. |
| `FillReceipt` | `["fill_receipt", route, fill_id]` | finalize / execute / retry / recover | Lifecycle status; `init` → one per fill; never closeable (replay guard). |
| Route vault (ATA) | ATA of route PDA | Across fill (in), `finalize_fill` (out) | Receives the raw Across fill. |
| Execution vault (ATA) | ATA under `["execution", route]` authority | finalize (in), actions/recover (out) | Holds settled funds during action execution. |
| Scratch authority | `["scratch", route]` | verified-CPI engine | Temporary, bounded holder for verified-CPI inputs; **distinct** from the execution authority so a hostile inner program can never reach the vault. |

There are **three distinct signing authorities** on the destination side — the route PDA (route vault), the execution authority (execution vault), and the scratch authority (verified-CPI input). The separation is load-bearing; see §7.

### 5.3 Adapter-owned

| Account | Seeds | Notes |
| --- | --- | --- |
| Adapter authority | `["adapter_authority", sra_config]` | Signs custody token moves; not a Borsh account. |
| Adapter custody (ATA) | ATA under adapter authority | Holds input tokens mid-deposit. |
| `VerifiedFill` | `["verified_fill", adapter_program_id, fill_id]` | Adapter-minted fill attestation; `fill_id` is the Across relay hash or the CCTP message nonce. **The handler reads it as raw bytes** (discriminator + exact layout check), not via an Anchor import, so multiple adapter programs can produce compatible attestations. |

---

## 6. Trust model and actors

| Actor | Trust | Capability |
| --- | --- | --- |
| **Owner** | Trusted (per their own SRA/route) | Creates the source SRA and destination route; manages the source initiator/active flag and destination policy; retries or recovers destination execution; recovers adapter custody and source-vault funds. |
| **Configured initiator (source)** | Semi-trusted | Can submit `trigger` and move pre-funded SRA-vault value through an allow-listed adapter, choosing amounts and adapter-specific terms within the immutable route, fee, slippage, and pairing constraints. Cannot alter the destination tuple. |
| **Relayer / filler / executor** | **Untrusted** | Fills via Across or submits CCTP `receive_message`, supplies routing accounts for verified CPIs, submits `verify`/`finalize`/`execute`. Constrained entirely by on-chain checks. |
| **Quoter** | Trusted per-route (address committed in the action) | Signs a `min_amount_out` bound for each verified-CPI action; only the committed quoter's signature is accepted. |
| **Adapter program** | Trusted per SRA/route (must be in `allowed_adapters`) | Receives source net custody and performs the bridge CPI; on destination, mints the `VerifiedFill` proof. A compromised **allow-listed** adapter can take source custody or lie about destination amount/mint/chain — this is the sharpest trust edge. |
| **Across SpokePool** | Trusted, pinned by constant | Custodies bridged funds; fills routes. |
| **Circle CCTP v2** (attesters, MessageTransmitter, TokenMessengerMinter) | Trusted, programs pinned by constant | Burns source USDC and mints destination USDC once the attesters sign the message. Atomic receive uses Circle's live checks; legacy verification re-checks the attestation against the later signer set. |
| **Inner target programs** (swaps, etc.) | **Untrusted** | Run via scratch-bounded CPI with a pinned destination and a balance-diff output floor. |

**Assets at risk:** passively deposited source-vault and adapter-custody balances, the full destination fill amount (in route/execution vaults), and any action input. The most consequential compromise is an allow-listed adapter, followed by a compromised configured initiator for its SRA, a dishonest committed quoter, and weaknesses in verified-CPI account pinning.

---

## 7. Load-bearing invariants

On the source side, `trigger` may be signed only by the configured initiator, spends only the existing SRA vault, uses the immutable stored destination tuple, and hands custody only to an executable allow-listed adapter. The handler and adapter mutually attest adjacent instruction data, and any adapter failure rolls the fee transfer, custody transfer, and checked `SraConfig.deposit_nonce` increment back atomically. The owner signature is deliberately absent from this hot path, so `manage_sra` is the owner's control for rotating the initiator or pausing future triggers.

The following properties are the load-bearing destination invariants. Each is a good audit target — try to break it.

1. **Fill and amount authenticity.** Across evidence is bound to the canonical fill-status account and relay hash, subject to the documented owner fallback after closure. `receive_cctp_mint` records the actual route vault credit from Circle’s receive. Legacy CCTP verification relies on the owner to select the executed attested message for a used nonce.
2. **Per-route adapter trust.** Only attestations owned by a program in `allowed_adapters` are honored; any other `VerifiedFill` is inert.
3. **Replay-once at two layers.** `VerifiedFill` (`init` per adapter + fill ID: the Across relay hash or the CCTP nonce) and `FillReceipt` (`init` per route+fill_id, never closeable).
4. **Custody moves are PDA-signed.** Every token move is signed by a handler-controlled PDA (route / execution authority / scratch authority). Relayers supply accounts, never signing authority.
5. **Action commitment.** Executed actions are *exactly* those committed at `create_route` (hash-checked). A relayer cannot inject, drop, or reorder.
6. **Redirect resistance.** Static transfers must exact-match `ATA(recipient, expected_mint)` and require its token authority to remain the recipient. Verified-CPI outputs are pinned to the owner's ATA and require its token authority to remain the route owner.
7. **CPI containment.** Verified-CPI input is bounded to the scratch account (`input_bps` of the finalized fill amount), the inner CPI is signed only by the scratch authority (never the execution authority), the output is pinned to the owner's ATA, `min_out` is enforced by post-fee balance diff, and the scratch is swept empty afterward.
8. **Quote integrity.** `min_out` is quoter-signed over a context hash (route ‖ fill_id ‖ action_index), the chain ID, and an expiry — no cross- fill, cross-action, or cross-chain replay.
9. **Receipt-scoped recovery.** A funded `Finalized` or `ActionsFailed` receipt can be recovered for its finalized amount. Recovery never sweeps another fill, donations, or floor dust (at most `actions - 1` base units per successful fill). There is no surplus withdrawal.

The owner-signed after-close fallback is an exception to item 1's live-status proof; it substitutes owner attestation for historical fill evidence as described in §12.

---

## 8. Cross-chain encoding

- **Chain ID.** `SOLANA_CHAIN_ID = 34_268_394_551_451` (Across's SVM chain identifier). It is bound into every relay hash and every signed quote. It must match the Across SVM SpokePool's configured chain ID. (An earlier incorrect value was fixed; confirm the constant, not any external doc.)
- **EVM wire words** (`sra-common/src/abi.rs`). Exposes a single helper, `u256_from_u64`, which produces the big-endian 32-byte word for the Across `output_amount` wire field. There is **no SRA message encoder**: the Across deposit carries an **empty message envelope** (the destination executes via its own instructions, not an EVM callback), while `recipient` is identity-committed in the SRA config hash and transmitted directly as the Across destination recipient.
- **Across SpokePool** is pinned by `ACROSS_SPOKE_POOL_ID` (`DLv3NggMiSaef97YCkew5xKUHDh13tVGZ7tydt3ZeAru`).
- **CCTP.** `cctp_destination` maps each of the 12 supported mainnet EVM chain IDs to a Circle domain and native USDC address; `chain_id_for_cctp_domain` resolves the inbound chain. BNB is omitted because CCTP v2 there is USYC-only. `CCTP_MESSAGE_TRANSMITTER_V2_ID`, `CCTP_TOKEN_MESSENGER_MINTER_V2_ID`, and `USDC_MINT` pin the programs and the Solana mint. The adapter reads CCTP v2 messages at fixed big-endian offsets (148-byte header, 228-byte burn body, then optional hook data); u64 money fields sit in 32-byte slots whose top 24 bytes must be zero.

---

## 9. Fees and slippage

- **Where:** the protocol fee is taken **once, on the source side** in `trigger`. The destination forwards the full verified amount — there is no destination fee.
- **Sponsorship is admin-gated (EVM `allowSponsored` parity):** a deposit with `is_sponsor = true` is rejected (`SponsoredNotAllowed`) unless the admin set `allow_sponsored` on the `ProtocolFeeConfig`; an absent config disallows it. The gate runs before fee resolution, so a depositor cannot self-declare sponsorship to zero the fee.
- **Resolution order (short-circuits in this order):**
  1. sponsor flag (admin-authorized per the gate above) → fee 0 (returns before any bounds check);
  2. fee recipient == `Pubkey::default()` → fee 0 (globally disabled);
  3. no `ProtocolFeeConfig` present → fee 0;
  4. otherwise: per-call override (if `allow_override`) → per-mint asset tier → default bps.
- **Math:** `fee = floor(amount * bps / 10_000)` via a u128 intermediate. `MAX_FEE_BPS = 1000` (10%) is enforced at config-set time.
- **Slippage floor:** `trigger` computes the minimum from the net input after protocol fees and rounds up once in destination base units. `MAX_SLIPPAGE_BPS = 10_000` (100%, no effective cap). CCTP separately requires its worst-case delivery, `net_input_amount - max_fee`, to cover `output_amount`.

Because the sponsor and disabled-fee paths short-circuit *before* the override bounds check, a sponsored deposit can never trip a "fee too high" error — this mirrors the EVM ordering deliberately.

---

## 10. Quoter / signed-quote co-signing (destination actions)

Verified-CPI actions do not trust the relayer's claimed output. Instead the committed **quoter** signs a fixed-layout message binding:

```
context_hash = keccak256(route ‖ fill_id ‖ action_index)
+ input_mint, output_mint, input_amount, min_amount_out, expiry, SOLANA_CHAIN_ID
```

The engine locates the ed25519 signature via the Instructions sysvar, verifies it against the route-committed quoter pubkey, and reconstructs the message from the on-chain action context — so a quote is valid for exactly one (route, fill, action) and cannot be replayed. The quote is effectively a transaction co-signature: it must be produced inside the blockhash window, not held until expiry. **There is no on-chain oracle fallback** — an expired or absent quote hard-rejects the action.

---

## 11. External dependencies / CPIs

| Program | Used by | For |
| --- | --- | --- |
| SPL Token / Token-2022 (via `token_interface`) | handler + adapter | `transfer_checked` on all custody moves; Token-2022 supports permissioned/hooked output mints. |
| Associated Token Program | handler + adapter | Vault/recipient/custody ATA init. |
| System Program | all | Account allocation. |
| Across SVM SpokePool | Across adapter | Source: CPI `deposit_now`. Destination: read the pinned `FillStatusAccount` (no CPI). |
| Circle CCTP v2 TokenMessengerMinter | CCTP adapter | Source: CPI `deposit_for_burn` (IDL vendored from `circlefin/solana-cctp-contracts@ec16e95`). |
| Circle CCTP v2 MessageTransmitter | CCTP adapter | Destination: CPI `receive_message` and measure the credit; legacy verification reads the pinned transmitter and used-nonce accounts. |
| Untrusted target program | handler (verified-CPI engine) | Dynamic action CPI, contained per §7. |
| Instructions sysvar | handler + adapter | Paired source/adapter instruction attestation; ed25519 quote location. |
| `secp256k1_recover` syscall | CCTP adapter | Recover attester addresses from CCTP attestation signatures. |

---

## 12. Known caveats and open EVM-parity divergences

Flagged proactively so they are not mistaken for findings. Some are deliberate Solana-vs-EVM differences; a few are tracked gaps for a future re-sync.

**Deliberate divergences (intended):**

- **Empty bridge envelope.** No SRA routing metadata travels in the Across packet; the destination reads routing from its own route PDA.
- **No `app_id` / app-keyed fees.** Fees are a global `ProtocolFeeConfig` plus optional per-mint tiers; there is no per-app fee attribution.
- **Permissionless-but-allowlisted destination execution.** EVM gates `executeOnTarget` on the initiator; Solana makes `execute_actions` permissionless but requires an executor in the route's `allowed_executors`.
- **Fail-closed CPI.** Solana cannot try/catch a mid-CPI revert, so an under-`min_out` swap reverts the whole transaction rather than soft-failing — strictly more conservative than EVM.
- **Fail-closed vault shortfall.** If the route vault is short of the verified amount, `finalize_fill` aborts and the fill stays recoverable.

**Tracked gaps / trust assumptions (worth an auditor's eye):**

- **`initialize_fee_config` is first-caller-wins.** The singleton `FeeConfig` PDA records whatever `admin` signs the first (and only possible) initialization — there is no compiled-in governance key or upgrade-authority check. An attacker who front-runs deployment claims global fee governance permanently: fee recipient, fees up to 10%, sponsorship policy. They cannot alter already-signed deposits (the exact fee is recomputed and matched), but the role is captured. Mitigation is operational: `scripts/initialize-fee-config.ts` must be run immediately after (ideally atomically with) program deployment, and the deployer must verify the resulting `FeeConfig.admin` before any announcement or use. Deployment ordering — not on-chain logic — is the security boundary here.

- **No Across integrator/referral ID** on the source deposit (EVM appends one).
- **Across deposits into Solana require a usable exclusivity window.** The origin must name a destination Solana relayer with its full 32-byte public key and choose a window that outlasts the expected verification delay. `verify_across_fill` must run by the emitted `exclusivity_deadline`, unless exclusivity lasts through `fill_deadline`. A zero or expired window cannot authenticate the executed amount from Across's status. The EVM `sra-stx` adapter's 20-byte `address` parameter cannot encode an arbitrary Solana relayer, so that origin path is unsupported until its encoding changes. The owner can recover the route mint through `recover_unverified_fill` without running the route's actions.
- **No oracle fallback** for `min_out` (signed quote is the only path; oracle configs are refused at `create_route`).
- **Shared execution vault per route.** Finalization, execution and recovery account for one receipt at a time. Reconcile any receipts left unbacked by a prior whole-vault recovery before accepting new fills on that route. Routes assume a single tenant (owner == route controller).
- **Restricted Token-2022 output** may be frozen, clawed back, vetoed by a transfer hook, or non-transferable; routes must opt in explicitly to accept such mints.
  A base freeze authority requires opt-in even without extensions. Legacy SPL output policy is unchanged.
- **Unsupported source and execution-authority assets.** Token-2022 balances in source vaults or adapter custody, SOL at a source config or adapter authority, and unrelated assets at a destination execution authority remain without an owner exit. The route builder must show the supported mint and token program before funding.
- **Restricted Token-2022 route recoveries** use ordinary checked transfers. A mint's freeze, hook, non-transferable, or fee rules can limit or reduce the recovered amount.
- **CPI depth.** Solana's ~4–5 level CPI stack is a hard ceiling; deep swap routes plus token-hook accounts can exhaust it.
- **Closed fill-status fallback trust.** Across permits the recorded relayer to close a `FillStatusAccount` after its deadline. Once closed, current account state cannot prove the historical fill, so `verify_across_fill_after_close` deliberately substitutes the affected route owner's signature. The fallback is unavailable before the deadline or while any live/nonempty status account exists, remains bound to the canonical relay hash and route, accepts only relays whose slow-fill window was empty, and creates the ordinary non-closeable `VerifiedFill`. This trust downgrade is scoped to the owner's own route and cannot move funds directly or bypass `finalize_fill`. A System-owned, data-empty canonical status PDA can also be one that never existed; the owner can attest a fabricated relay and then use `finalize_fill` against available route-vault funds. This path therefore trusts the route owner with that liquidity.
- **Route execution budget.** Every `VerifiedCpi` action commits its maximum `inner_data` length. `create_route` calculates the standalone native-v1 execute/retry envelope with signed quotes, configuration, Borsh overhead and worst-case distinct free accounts, and rejects routes over 4,096 bytes or 64 addresses. The shared executor rejects runtime data above each commitment before changing balances or receipts. A four-action, 42-slot route with 338 bytes per action fits exactly at 4,096 bytes and 46 addresses; adding one byte is rejected at creation. A single 32-slot action can declare 2,285 bytes at the same size boundary. See `TOB-SSRA-10.md` for the formula and nonproduction route recreation impact.

---

## 13. Building, testing, reproducing

Toolchain: Rust 1.93.1 (pinned), Anchor 1.2.0, Solana CLI 3.1.11, Node.js 22.12+, Yarn, LiteSVM 0.16.0.

```bash
yarn install
NO_DNA=1 anchor build --program-name sra_handler --arch v0
NO_DNA=1 anchor build --program-name sra_cctp_adapter --arch v0
NO_DNA=1 anchor build --program-name sra_across_adapter --arch v0
NO_DNA=1 anchor build --program-name mock_cctp --arch v0
NO_DNA=1 anchor build --program-name mock_spoke_pool --arch v0
NO_DNA=1 anchor build --program-name mock_swap --arch v0
```

Three test surfaces:

```bash
# 1. LiteSVM Rust tests (in-process, primary behavioural coverage).
#    Requires the program build first — the suite loads target/deploy/*.so.
cargo test --workspace
cargo test -p sra-handler --test manage_sra
cargo test -p sra-handler --test passive_trigger
cargo test -p sra-handler --test passive_cctp
cargo test -p sra-handler --test passive_across
cargo test -p sra-handler --test verify_cctp_mint
cargo test -p sra-handler --test receive_cctp_mint
cargo test -p sra-handler --test unverified_fill_recovery

# 2. Anchor + mocha smoke test (asserts the generated client surface).
NO_DNA=1 anchor test --skip-build --validator legacy

# 3. Surfpool E2E against the real Across svm-spoke and CCTP v2 programs (heavier).
NO_DNA=1 anchor build --ignore-keys --arch v0
NO_DNA=1 surfpool start --ci --network mainnet --legacy-anchor-compatibility
```

After the RPC health check succeeds, run the exact `Install branch programs` stage from the [source workflow](./.github/workflows/source-e2e-surfpool.yml) or [destination workflow](./.github/workflows/dest-e2e-surfpool.yml). It clones placeholder accounts, assigns the local upgrade authority, and deploys the handler plus both adapters.

```bash
NO_DNA=1 cargo test -p sra-handler --test source_e2e_surfpool -- --ignored --nocapture
NO_DNA=1 cargo test -p sra-handler --test dest_e2e_surfpool -- --ignored --nocapture
```

The Rust LiteSVM tests are the source of truth for behaviour; the TS suite is a thin client-surface smoke test. Repository-constructed application and test transactions use native transaction v1 with inline account addresses and explicit `TransactionConfig` compute-unit and loaded-account-data limits. Dependency-owned `litesvm-token` fixture APIs and `LiteSVM::airdrop` still use internal legacy setup transactions. The Surfpool suites cover the native-v1 source and destination application paths without Address Lookup Tables. Stock Anchor/Solana loader deployment remains the sole repository-controlled legacy transaction exception. A Foundry golden-vector suite cross-validates the ABI encoding against the EVM implementation.

---

## 14. Suggested audit focus, in priority order

1. **`VerifiedFill` production and consumption.** Review both Across verification paths, CCTP atomic receive and measured credit, owner relay, legacy owner-signed verification, and `finalize_fill`’s adapter and field checks. Review the owner exit’s fill-ID retirement.
2. **The verified-CPI engine** (`execute_actions` / `verified_engine`): scratch bounding, authority separation, destination pinning, `min_out` balance-diff, account-template resolution of Free vs Fixed slots, and signed-quote verification. Try to smuggle value out via a hostile account set.
3. **Replay and state machine.** `FillReceipt` transitions, `init`-not- `init_if_needed`, the no-strand exit paths, and the pause gate coverage.
4. **Paired-instruction attestation** on the source side — can either half run in isolation, or with a substituted counterpart?
5. **Fee resolution ordering** and the sponsor short-circuit; and the **slippage floor** decimal-normalization math.
6. **PDA seed derivations** in `sra-common/src/seeds.rs` — confirm every `#[account(seeds = …)]` matches, and that the config/route hash preimages cover all identity fields.
