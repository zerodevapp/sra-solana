# TOB-SSRA-10 execution budget

Each `VerifiedCpi` action declares `max_inner_data_len`. The declaration is part of the Borsh action list stored in `SolanaSraRoute` and hashed into its PDA. Route creation rejects a declaration whose maximum execute or retry transaction exceeds 4,096 serialized native v1 bytes or 64 inline addresses. The shared execute/retry path rejects runtime data above its action's declaration before moving tokens or changing the receipt.

The envelope uses one signer who also pays, eight fixed handler accounts, one handler program address, one shared ed25519 program address when quotes are present, and one distinct program address per verified CPI. A fixed `TokenProgram` slot reuses the handler token program, while fixed `SigningAuthority` and `Source` slots reuse two shared scratch accounts across actions. Fixed `Destination` and `OutputMint` slots can add two addresses per action; every `Free` slot and SPL transfer destination can be distinct. It includes the v1 version byte, 64 byte transaction signature, 41 byte message header, 8 byte transaction configuration with explicit compute and loaded-account-data limits, 32 bytes per inline address, 4 bytes per instruction header, one byte per account index, the Anchor discriminator, fill ID, Borsh vector and data length prefixes, fixed runtime fields, and a 240 byte ed25519 quote instruction per verified CPI. It uses no Address Lookup Tables. Retry has the same eight fixed accounts and one signature when the owner pays.

For `V` verified CPI actions, `S` SPL transfers, `F` total free template slots, `T` total template slots and `D` total declared runtime bytes, the conservative address count is `A = 9 + 3(V > 0) + 3V + S + F`. The handler action account index count is `I = V + S + T`. Serialized bytes are `B = 170 + 32A + I + 264V + D`. The route is admitted only when `A <= 64` and `B <= 4,096`, after the existing per-action slot and action-count checks. The test builder compiles and serializes these boundaries with native v1 and role-correct fixed accounts.

A flat 256 byte cap per action excludes a valid single 32 slot route that carries 2,285 bytes at the 4,096 byte boundary. A global aggregate limit without per-action declarations cannot tell which pinned callee needs which part of the budget. Per-action declarations admit larger payloads where the rest of the transaction leaves room.

| Role-correct route and declared runtime bytes | Serialized v1 bytes | Addresses | Admission |
| --- | ---: | ---: | --- |
| Four verified CPIs, 42 slots, `[338, 338, 338, 338]` | 4,096 | 46 | Accepted for execute and retry |
| Four verified CPIs, 42 slots, `[339, 338, 338, 338]` | 4,097 | 46 | Rejected at creation |
| Four verified CPIs, 60 slots, `[190, 190, 189, 189]` | 4,096 | 64 | Accepted for execute and retry |
| Four verified CPIs, 61 slots, zero runtime bytes | Below 4,096 | 65 | Rejected at creation |
| One verified CPI, 32 slots, 2,285 runtime bytes | 4,096 | 42 | Accepted |

The 42-slot, 4,097-byte case was replayed against a clean copy of `origin/cctpV2`: its old validator admitted the route, then the native v1 builder reported `v1 transaction is 4097 bytes; maximum is 4096`. The same declared route is rejected by this patch before account creation. The former 4,088-byte repository fixture assigned a fresh key even to fixed template roles; the new measurements use the keys those roles require.

Adding the `u16` field changes `VerifiedCpi` Borsh encoding, `SolanaAction::INIT_SPACE` from 203 to 205, and `SolanaSraRoute::INIT_SPACE` from 1,442 to 1,450. It changes `CreateRouteParams.action_config`, route hashes and PDAs, and the handler and adapter IDLs. The old `MAX_ROUTE_TEMPLATE_SLOTS` constant is removed because the envelope now admits or rejects each action shape and declaration directly. Clients must regenerate bindings, supply the field, and derive new route addresses. Execute and retry instruction data remain unchanged. This branch has no production deployment, so existing nonproduction routes should be recreated before using the rebuilt programs. There is no in-place route migration.

The guarantee covers a standalone execute or retry with the required signed quote instructions and explicit native v1 compute and loaded-account-data configuration. Extra instructions, a separate fee payer, priority-fee or heap fields, and callee-specific compute or state requirements can consume additional resources; clients should serialize their actual transaction before funding a route.
