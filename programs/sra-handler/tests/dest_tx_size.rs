//! Destination packet-size validation.
//!
//! Solana enforces a hard ~1232-byte packet limit on a serialized transaction.
//! The destination settlement flow is composed from three instructions, batched
//! by the SDK into versioned transactions behind a compute-budget request:
//!   * `verify_across_fill` (adapter) + `finalize_fill` (handler) — records the
//!     fill and moves the bridged amount into the route's execution vault.
//!   * `execute_actions` (handler) — runs the route's committed `action_config`
//!     (`SplTransfer`s and/or `VerifiedCpi` swaps, each of those preceded by its
//!     own ed25519 signed-quote instruction).
//!
//! These canaries pin each shape's serialized size so a future change that grows
//! the static account set (or the action payload) is caught before it silently
//! pushes a real transaction past the packet limit.
//!
//! A transaction's serialized size is a pure function of its account count and its
//! instruction-data length — not of whether the referenced accounts exist on-chain.
//! The route stores its committed `action_config` typed on-chain; `execute_actions`
//! reads it from there instead of carrying it as instruction data, so its wire size
//! tracks only the per-action runtime data and remaining accounts. So these tests
//! build the genuine instructions, via the same builders the SDK uses, at the
//! heaviest payload the program accepts, and serialize them — they never submit.
//! (Executing the `VerifiedCpi` path end-to-end belongs to the compute-budget and
//! end-to-end suites; here only the wire size matters.)
//!
//! Two findings the shapes make concrete:
//!   * `verify_across_fill` + `finalize_fill` is **action-config independent** —
//!     neither instruction carries `action_config`. There is one verify+finalize
//!     shape regardless of how many actions the route commits; it is the floor
//!     canary, and it fits even without an address lookup table.
//!   * An address lookup table is **mandatory only for the heavy
//!     `execute_actions(VerifiedCpi)` shape** — a Jupiter-scale inner route fills
//!     the account list. The lighter shapes fit unaided.

mod common;

use common::*;
use solana_sdk::{
    hash::Hash,
    instruction::{AccountMeta, Instruction},
    message::{v0, AddressLookupTableAccount, VersionedMessage},
    packet::PACKET_DATA_SIZE,
    pubkey::Pubkey,
    signature::Keypair,
    signer::Signer,
    transaction::VersionedTransaction,
};
use sra_common::{
    constants::{
        MAX_ACTION_IDXS, MAX_ROUTE_TEMPLATE_SLOTS, MAX_TEMPLATE_SLOTS, MAX_VERIFIED_CPI_ACTIONS,
    },
    errors::SraError,
    quote::{action_context_hash, signed_quote_message},
    types::{validate_action_config, AccountTemplate, FixedRole, MinOut, SlotRole, SolanaAction},
};

const AMOUNT: u64 = 1_000_000;
const FILL_ID: [u8; 32] = [9u8; 32];
/// Matches `sample_create_route_params` — the route's bound source chain.
const SOURCE_CHAIN_ID: u64 = 42_161;
const BPS_TOTAL: u16 = 10_000;
/// Far-future fixed unix expiry for the representative signed quote (never executed).
const EXPIRY: i64 = 1_900_000_000;
// Representative VerifiedCpi quote figures (sized, never executed here).
const VAULT: u64 = 4_000_000;
const MIN_OUT: u64 = 2_900_000;
/// Runtime payload each `VerifiedCpi` is budgeted for at `create_route`: room for
/// an aggregator route plan, not the few-byte mock-swap payload. It rides as
/// runtime instruction data, so `validate_action_config` cannot bound it;
/// `MAX_VERIFIED_CPI_ACTIONS` and `MAX_ROUTE_TEMPLATE_SLOTS` are derived against it.
const INNER_DATA_LEN: usize = 128;
/// The four pinned roles `validate_action_config` requires of every template.
const MIN_TEMPLATE_SLOTS: usize = 4;

struct Dest {
    payer: Keypair,
    owner: Keypair,
    route: Pubkey,
    route_config_hash: [u8; 32],
    mint: Pubkey,
}

/// A signer plus a real route PDA + its `route_config_hash`, both derived (not
/// submitted): every instruction PDA hangs off `route` + `mint`, and the size of
/// the resulting transaction is independent of the route's on-chain existence.
fn dest() -> Dest {
    let payer = Keypair::new();
    let owner = Keypair::new();
    let mint = Pubkey::new_unique();
    let params = sample_create_route_params(mint, [7u8; 32]);
    let route_config_hash = route_config_hash_for(&owner.pubkey(), &params);
    let (route, _) = derive_route_pda(&owner.pubkey(), &route_config_hash, &params.salt);
    Dest {
        payer,
        owner,
        route,
        route_config_hash,
        mint,
    }
}

/// Compile `ixs` behind the SDK's compute-budget request into a v0 transaction
/// (optionally with lookup tables), paid by `signers[0]` and signed by all of them.
fn compile_v0(
    signers: &[&Keypair],
    ixs: &[Instruction],
    lookup_tables: &[AddressLookupTableAccount],
) -> VersionedTransaction {
    let ixs = [&[compute_budget_ix()], ixs].concat();
    let msg = v0::Message::try_compile(&signers[0].pubkey(), &ixs, lookup_tables, Hash::default())
        .expect("compile v0 message");
    VersionedTransaction::try_new(VersionedMessage::V0(msg), signers).expect("sign versioned tx")
}

fn serialized_len(tx: &VersionedTransaction) -> usize {
    bincode::serialize(tx).expect("bincode serialize tx").len()
}

// --- Shape builders ------------------------------------------------------------

/// The `verify_across_fill` + `finalize_fill` instruction pair for a fresh fill.
fn verify_finalize_ixs(d: &Dest) -> Vec<Instruction> {
    let relay_data = sample_relay_data(d.route, d.mint, SOURCE_CHAIN_ID, AMOUNT);
    let relay_hash = relay_hash_for(&relay_data);
    let (verified_fill, _) = derive_verified_fill_pda(&relay_hash);
    vec![
        verify_across_fill_ix(&d.payer.pubkey(), &d.route, relay_hash, relay_data),
        finalize_fill_ix(
            &d.payer.pubkey(),
            &d.route,
            d.route_config_hash,
            &verified_fill,
            relay_hash,
            &d.mint,
        ),
    ]
}

/// The owner-attested `verify_across_fill_after_close` + `finalize_fill` pair —
/// the recovery shape used after Across reclaims the fill-status PDA.
fn fallback_finalize_ixs(d: &Dest) -> Vec<Instruction> {
    let relay_data = sample_relay_data(d.route, d.mint, SOURCE_CHAIN_ID, AMOUNT);
    let relay_hash = relay_hash_for(&relay_data);
    let verified_fill = derive_verified_fill_pda(&relay_hash).0;
    vec![
        verify_across_fill_after_close_ix(
            &d.payer.pubkey(),
            &d.owner.pubkey(),
            &d.route,
            relay_hash,
            relay_data,
        ),
        finalize_fill_ix(
            &d.payer.pubkey(),
            &d.route,
            d.route_config_hash,
            &verified_fill,
            relay_hash,
            &d.mint,
        ),
    ]
}

/// `finalize_fill` alone (the second half of the pair), for batching with
/// `execute_actions`.
fn finalize_only_ix(d: &Dest) -> Instruction {
    verify_finalize_ixs(d).remove(1)
}

/// A template pinning the four required roles, padded with `Free` routing slots
/// to `slots`; at `MAX_TEMPLATE_SLOTS` it is the account-count envelope of a
/// Jupiter-scale inner route.
fn template(slots: usize) -> AccountTemplate {
    assert!(slots >= MIN_TEMPLATE_SLOTS);
    let mut roles = vec![
        SlotRole::Fixed(FixedRole::SigningAuthority),
        SlotRole::Fixed(FixedRole::Source),
        SlotRole::Fixed(FixedRole::Destination),
        SlotRole::Fixed(FixedRole::OutputMint),
    ];
    roles.resize(slots, SlotRole::Free);
    AccountTemplate { slots: roles }
}

/// `execute_actions` over one `VerifiedCpi` per entry of `templates` (its slot
/// count), each with its own program, `INNER_DATA_LEN` bytes of runtime data and
/// its OWN ed25519 signed quote — the quote's context hash folds the action index,
/// so one quote cannot cover another — plus `spl` `SplTransfer`s, an equal bps
/// share each. Returns the committed actions and `[ed25519 × n, execute_actions]`.
fn execute_actions_shape(
    d: &Dest,
    templates: &[usize],
    spl: usize,
) -> (Vec<SolanaAction>, Vec<Instruction>) {
    let actions = templates.len() + spl;
    assert_eq!(BPS_TOTAL as usize % actions, 0, "equal bps shares");
    let bps = BPS_TOTAL / actions as u16;
    let mut ixs = Vec::new();
    let mut action_config = Vec::new();
    let mut runtimes = Vec::new();
    let mut metas = Vec::new();

    for (i, slots) in templates.iter().enumerate() {
        let program_id = Pubkey::new_unique();
        let output_mint = Pubkey::new_unique();
        let quoter = Keypair::new();
        action_config.push(SolanaAction::VerifiedCpi {
            program_id,
            input_mint: d.mint,
            input_bps: bps,
            account_template: template(*slots),
            output_mint,
            min_out: MinOut::SignedQuote {
                quoter: quoter.pubkey(),
            },
            allow_permissioned_output: false,
        });
        // The per-action run: [inner program, then one account per template slot].
        metas.push(AccountMeta::new_readonly(program_id, false));
        metas.extend((0..*slots).map(|_| AccountMeta::new(Pubkey::new_unique(), false)));
        runtimes.push(runtime(vec![0u8; INNER_DATA_LEN], MIN_OUT, EXPIRY));

        let context_hash = action_context_hash(&d.route, &FILL_ID, i as u8);
        let message =
            signed_quote_message(&context_hash, &d.mint, &output_mint, VAULT, MIN_OUT, EXPIRY);
        ixs.push(ed25519_quote_ix(&quoter, &message));
    }
    for _ in 0..spl {
        let recipient = Pubkey::new_unique();
        action_config.push(SolanaAction::SplTransfer {
            recipient,
            amount_bps: bps,
        });
        metas.push(AccountMeta::new(derive_ata(&recipient, &d.mint), false));
    }

    ixs.push(execute_actions_ix_full(
        &d.payer.pubkey(),
        &d.route,
        FILL_ID,
        runtimes,
        &d.mint,
        metas,
    ));
    (action_config, ixs)
}

// --- verify_across_fill + finalize_fill (action-config-independent floor) ------

#[test]
fn dest_verify_finalize_2ix_fits_within_packet_limit_with_alt() {
    let d = dest();
    let ixs = verify_finalize_ixs(&d);
    let alt = representative_lookup_table(&ixs);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[alt]));

    println!("dest verify+finalize 2-IX with ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size <= PACKET_DATA_SIZE,
        "verify+finalize with ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit",
    );
}

#[test]
fn dest_verify_finalize_2ix_fits_without_alt() {
    let d = dest();
    let ixs = verify_finalize_ixs(&d);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[]));

    // Unlike the source pair, verify+finalize touches few accounts and fits
    // unaided — an address lookup table is not mandatory for this shape.
    println!("dest verify+finalize 2-IX without ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size <= PACKET_DATA_SIZE,
        "verify+finalize without ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit",
    );
}

#[test]
fn dest_owner_fallback_finalize_2ix_fits_with_alt() {
    let d = dest();
    let ixs = fallback_finalize_ixs(&d);
    let alt = representative_lookup_table(&ixs);
    let size = serialized_len(&compile_v0(&[&d.payer, &d.owner], &ixs, &[alt]));

    println!("dest owner fallback+finalize 2-IX with ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size <= PACKET_DATA_SIZE,
        "owner fallback+finalize with ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit",
    );
}

// --- execute_actions: SplTransfer (max actions) --------------------------------

#[test]
fn dest_finalize_plus_max_spl_execute_actions_fits_with_alt() {
    let d = dest();
    let (_, mut ixs) = execute_actions_shape(&d, &[], MAX_ACTION_IDXS);
    ixs.insert(0, finalize_only_ix(&d));
    let alt = representative_lookup_table(&ixs);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[alt]));

    println!("dest finalize + execute_actions(max SplTransfer) with ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size <= PACKET_DATA_SIZE,
        "finalize + max-SplTransfer execute_actions with ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit",
    );
}

// --- execute_actions: single VerifiedCpi (Jupiter-scale, ALT-mandatory) --------

#[test]
fn dest_single_verified_cpi_execute_actions_exceeds_without_alt() {
    let d = dest();
    let (_, ixs) = execute_actions_shape(&d, &[MAX_TEMPLATE_SLOTS], 0);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[]));

    // The Jupiter-scale account list pushes even a single verified swap past the
    // limit unaided — an address lookup table is mandatory for it.
    println!("dest execute_actions(1 VerifiedCpi, max template) without ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size > PACKET_DATA_SIZE,
        "single-VerifiedCpi execute_actions without ALT is {size} bytes, expected to exceed the {PACKET_DATA_SIZE}-byte packet limit (ALT-mandatory shape)",
    );
}

#[test]
fn dest_finalize_plus_single_verified_cpi_execute_actions_fits_with_alt() {
    let d = dest();
    // [ed25519, finalize, execute_actions(1 VerifiedCpi)] — the SDK can batch the
    // settle and one verified swap; measure whether the combined shape still fits.
    let (_, mut ixs) = execute_actions_shape(&d, &[MAX_TEMPLATE_SLOTS], 0);
    ixs.insert(1, finalize_only_ix(&d));
    let alt = representative_lookup_table(&ixs);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[alt]));

    println!("dest finalize + execute_actions(1 VerifiedCpi, max template) with ALT: {size} / {PACKET_DATA_SIZE} bytes");
    assert!(
        size <= PACKET_DATA_SIZE,
        "finalize + 1-VerifiedCpi execute_actions with ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit — split into separate transactions (FillReceipt gates the sequence)",
    );
}

// --- execute_actions: the create_route admission caps -------------------------
//
// Pins MAX_VERIFIED_CPI_ACTIONS and MAX_ROUTE_TEMPLATE_SLOTS to the packet limit
// from both sides; the constants' docs say why a VerifiedCpi is ALT-incompressible.

/// The slot budget as templates; the array length pins the shape to
/// `MAX_VERIFIED_CPI_ACTIONS`.
const BUDGET_TEMPLATES: [usize; MAX_VERIFIED_CPI_ACTIONS] = [
    MAX_ROUTE_TEMPLATE_SLOTS - MAX_TEMPLATE_SLOTS,
    MAX_TEMPLATE_SLOTS,
];

/// `execute_actions_shape` over `templates` with an `SplTransfer` in every
/// remaining action entry, serialized with the ALT: its admission verdict and
/// wire size.
fn admission_and_size(d: &Dest, templates: &[usize]) -> (anchor_lang::Result<()>, usize) {
    let spl = MAX_ACTION_IDXS - templates.len();
    let (actions, ixs) = execute_actions_shape(d, templates, spl);
    let alt = representative_lookup_table(&ixs);
    let size = serialized_len(&compile_v0(&[&d.payer], &ixs, &[alt]));
    println!(
        "dest execute_actions({} VerifiedCpi × {templates:?} slots, {spl} SplTransfer) with ALT: {size} / {PACKET_DATA_SIZE} bytes",
        templates.len()
    );
    (validate_action_config(&actions), size)
}

#[test]
fn dest_route_at_template_slot_budget_fits_with_alt() {
    let (admitted, size) = admission_and_size(&dest(), &BUDGET_TEMPLATES);
    admitted.expect("route at the template-slot budget");
    assert!(
        size <= PACKET_DATA_SIZE,
        "route at the template-slot budget with ALT is {size} bytes, exceeds {PACKET_DATA_SIZE}-byte packet limit — lower MAX_ROUTE_TEMPLATE_SLOTS",
    );
}

#[test]
fn dest_route_over_template_slot_budget_rejected_and_exceeds_packet_limit() {
    let mut templates = BUDGET_TEMPLATES;
    templates[0] += 1;
    let (admitted, size) = admission_and_size(&dest(), &templates);
    assert_eq!(admitted.unwrap_err(), SraError::TooManyTemplateSlots.into());
    assert!(
        size > PACKET_DATA_SIZE,
        "one slot over the template-slot budget with ALT is {size} bytes; if this now fits, raise MAX_ROUTE_TEMPLATE_SLOTS",
    );
}

#[test]
fn dest_one_more_verified_cpi_rejected_and_exceeds_packet_limit() {
    let templates = [MIN_TEMPLATE_SLOTS; MAX_VERIFIED_CPI_ACTIONS + 1];
    let (admitted, size) = admission_and_size(&dest(), &templates);
    assert_eq!(
        admitted.unwrap_err(),
        SraError::TooManyVerifiedCpiActions.into()
    );
    assert!(
        size > PACKET_DATA_SIZE,
        "{} smallest-template VerifiedCpi with ALT is {size} bytes; if this now fits, re-derive MAX_VERIFIED_CPI_ACTIONS",
        templates.len(),
    );
}

/// The owner retry runs the same actions through the same account layout, so the
/// `execute_actions` canaries bound `retry_actions` too.
#[test]
fn dest_retry_actions_has_execute_actions_wire_size() {
    let d = dest();
    let [execute, retry] = [execute_actions_ix_full, retry_actions_ix_full].map(|ix| {
        ix(
            &d.owner.pubkey(),
            &d.route,
            FILL_ID,
            vec![],
            &d.mint,
            vec![],
        )
    });
    assert_eq!(
        (retry.accounts.len(), retry.data.len()),
        (execute.accounts.len(), execute.data.len())
    );
}
