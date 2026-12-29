mod common;

use anchor_lang::InstructionData;
use anchor_spl::token::ID as TOKEN_PROGRAM_ID;
use common::*;
use solana_hash::Hash;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::{
    v1::{MessageError, MAX_TRANSACTION_SIZE},
    VersionedMessage,
};
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction::versioned::VersionedTransaction;
use sra_common::{
    constants::{MAX_ACTION_IDXS, MAX_TEMPLATE_SLOTS},
    errors::SraError,
    quote::{action_context_hash, signed_quote_message},
    types::{
        execution_envelope, validate_action_config, AccountTemplate, FixedRole, MinOut, SlotRole,
        SolanaAction,
    },
};

const AMOUNT: u64 = 1_000_000;
const FILL_ID: [u8; 32] = [9u8; 32];
const SOURCE_CHAIN_ID: u64 = 42_161;
const BPS_TOTAL: u16 = 10_000;
const EXPIRY: i64 = 1_900_000_000;
const VAULT: u64 = 4_000_000;
const MIN_OUT: u64 = 2_900_000;
const INNER_DATA_LEN: usize = 256;
const OLD_TEMPLATE_SLOT_LIMIT: usize = 42;

struct Dest {
    payer: Keypair,
    owner: Keypair,
    route: Pubkey,
    route_config_hash: [u8; 32],
    mint: Pubkey,
}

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

fn finalize_only_ix(d: &Dest) -> Instruction {
    verify_finalize_ixs(d).remove(1)
}

fn max_spl_execute_ix(d: &Dest) -> Instruction {
    let recipients: Vec<Pubkey> = (0..MAX_ACTION_IDXS).map(|_| Pubkey::new_unique()).collect();
    let atas: Vec<Pubkey> = recipients.iter().map(|r| derive_ata(r, &d.mint)).collect();
    execute_actions_ix(&d.payer.pubkey(), &d.route, FILL_ID, &d.mint, &atas)
}

fn template(len: usize) -> AccountTemplate {
    let mut slots = vec![
        SlotRole::Fixed(FixedRole::TokenProgram),
        SlotRole::Fixed(FixedRole::SigningAuthority),
        SlotRole::Fixed(FixedRole::Source),
        SlotRole::Fixed(FixedRole::Destination),
        SlotRole::Fixed(FixedRole::OutputMint),
    ];
    slots.resize(len, SlotRole::Free);
    AccountTemplate { slots }
}

fn verified_cpi_ixs(d: &Dest, template_lens: &[usize]) -> (Vec<Instruction>, Vec<SolanaAction>) {
    let mut ixs = Vec::new();
    let mut action_config = Vec::new();
    let mut runtimes = Vec::new();
    let mut metas = Vec::new();

    for (i, &len) in template_lens.iter().enumerate() {
        let program_id = Pubkey::new_unique();
        let output_mint = Pubkey::new_unique();
        let quoter = Keypair::new();
        let account_template = template(len);
        let (scratch_authority, _) = derive_scratch_authority_pda(&d.route);
        let scratch = derive_ata(&scratch_authority, &d.mint);
        let destination = derive_ata(&d.owner.pubkey(), &output_mint);
        metas.push(AccountMeta::new_readonly(program_id, false));
        for slot in &account_template.slots {
            let (key, writable) = match slot {
                SlotRole::Fixed(FixedRole::TokenProgram) => (TOKEN_PROGRAM_ID, false),
                SlotRole::Fixed(FixedRole::SigningAuthority) => (scratch_authority, false),
                SlotRole::Fixed(FixedRole::Source) => (scratch, true),
                SlotRole::Fixed(FixedRole::Destination) => (destination, true),
                SlotRole::Fixed(FixedRole::OutputMint) => (output_mint, false),
                SlotRole::Free => (Pubkey::new_unique(), true),
            };
            metas.push(if writable {
                AccountMeta::new(key, false)
            } else {
                AccountMeta::new_readonly(key, false)
            });
        }
        action_config.push(SolanaAction::VerifiedCpi {
            program_id,
            input_mint: d.mint,
            input_bps: BPS_TOTAL / template_lens.len() as u16,
            max_inner_data_len: 256,
            account_template,
            output_mint,
            min_out: MinOut::SignedQuote {
                quoter: quoter.pubkey(),
            },
            allow_permissioned_output: false,
        });
        runtimes.push(runtime(vec![0u8; INNER_DATA_LEN], MIN_OUT, EXPIRY));

        let context_hash = action_context_hash(&d.route, &FILL_ID, i as u8);
        let message =
            signed_quote_message(&context_hash, &d.mint, &output_mint, VAULT, MIN_OUT, EXPIRY);
        ixs.push(ed25519_quote_ix(&quoter, &message));
    }

    ixs.push(execute_actions_ix_full(
        &d.payer.pubkey(),
        &d.route,
        FILL_ID,
        runtimes,
        &d.mint,
        metas,
    ));
    (ixs, action_config)
}

fn build_dest_v1_transaction(
    d: &Dest,
    ixs: &[Instruction],
    signers: &[&Keypair],
) -> VersionedTransaction {
    build_v1_transaction(&d.payer, signers, ixs, Hash::default(), DEFAULT_V1_CONFIG)
        .expect("build destination v1 transaction")
}

fn with_runtime_lengths(ixs: &[Instruction], lengths: &[usize]) -> Vec<Instruction> {
    let mut ixs = ixs.to_vec();
    ixs.last_mut().unwrap().data = sra_handler::instruction::ExecuteActions {
        fill_id: FILL_ID,
        verified_runtimes: lengths
            .iter()
            .map(|len| runtime(vec![0u8; *len], MIN_OUT, EXPIRY))
            .collect(),
    }
    .data();
    ixs
}

fn build_retry_v1_transaction(
    d: &Dest,
    execute_ixs: &[Instruction],
    lengths: &[usize],
) -> VersionedTransaction {
    let remaining = execute_ixs.last().unwrap().accounts[8..].to_vec();
    let retry = retry_actions_ix_full(
        &d.owner.pubkey(),
        &d.route,
        FILL_ID,
        lengths
            .iter()
            .map(|len| runtime(vec![0u8; *len], MIN_OUT, EXPIRY))
            .collect(),
        &d.mint,
        remaining,
    );
    let mut ixs = execute_ixs.to_vec();
    *ixs.last_mut().unwrap() = retry;
    build_v1_transaction(&d.owner, &[], &ixs, Hash::default(), DEFAULT_V1_CONFIG)
        .expect("build retry v1 transaction")
}

fn with_budgets(actions: &[SolanaAction], budgets: &[u16]) -> Vec<SolanaAction> {
    let mut actions = actions.to_vec();
    let mut budgets = budgets.iter();
    for action in &mut actions {
        if let SolanaAction::VerifiedCpi {
            max_inner_data_len, ..
        } = action
        {
            *max_inner_data_len = *budgets.next().unwrap();
        }
    }
    assert!(budgets.next().is_none());
    actions
}

fn assert_v1_shape(
    label: &str,
    transaction: &VersionedTransaction,
    expected_size: usize,
    expected_accounts: usize,
) {
    let size = serialized_v1_len(transaction);
    let accounts = transaction.message.static_account_keys().len();
    println!("{label}: {size} bytes, {accounts} accounts");
    assert!(matches!(&transaction.message, VersionedMessage::V1(_)));
    assert_eq!(size, expected_size);
    assert_eq!(accounts, expected_accounts);
    assert!(size <= MAX_TRANSACTION_SIZE);
}

#[test]
fn dest_verify_finalize_v1_size() {
    let d = dest();
    let transaction = build_dest_v1_transaction(&d, &verify_finalize_ixs(&d), &[]);

    assert_v1_shape("dest verify+finalize v1", &transaction, 954, 14);
}

#[test]
fn dest_owner_fallback_finalize_v1_size() {
    let d = dest();
    let ixs = fallback_finalize_ixs(&d);
    let transaction = build_dest_v1_transaction(&d, &ixs, &[&d.owner]);

    assert_v1_shape("dest owner fallback+finalize v1", &transaction, 1_051, 15);
    assert_eq!(transaction.message.header().num_required_signatures, 2);
}

#[test]
fn dest_finalize_plus_max_spl_v1_size() {
    let d = dest();
    let ixs = vec![finalize_only_ix(&d), max_spl_execute_ix(&d)];
    let transaction = build_dest_v1_transaction(&d, &ixs, &[]);

    assert_v1_shape("dest finalize+max SPL transfers v1", &transaction, 804, 17);
}

#[test]
fn dest_single_verified_cpi_v1_size() {
    let d = dest();
    let (ixs, _) = verified_cpi_ixs(&d, &[MAX_TEMPLATE_SLOTS]);
    let transaction = build_dest_v1_transaction(&d, &ixs, &[]);

    assert_v1_shape("dest single VerifiedCpi v1", &transaction, 2_067, 42);
}

#[test]
fn dest_finalize_plus_single_verified_cpi_v1_size() {
    let d = dest();
    let (mut ixs, _) = verified_cpi_ixs(&d, &[MAX_TEMPLATE_SLOTS]);
    ixs.insert(1, finalize_only_ix(&d));
    let transaction = build_dest_v1_transaction(&d, &ixs, &[]);

    assert_v1_shape(
        "dest finalize+single VerifiedCpi v1",
        &transaction,
        2_281,
        46,
    );
}

#[test]
fn dest_old_42_slot_shape_v1_size() {
    let d = dest();
    let mut lens = [OLD_TEMPLATE_SLOT_LIMIT / MAX_ACTION_IDXS; MAX_ACTION_IDXS];
    lens[0] += OLD_TEMPLATE_SLOT_LIMIT % MAX_ACTION_IDXS;
    let (ixs, action_config) = verified_cpi_ixs(&d, &lens);
    validate_action_config(&action_config).expect("42-slot route with 256-byte budgets");
    let transaction = build_dest_v1_transaction(&d, &ixs, &[]);

    assert_v1_shape(
        "dest four VerifiedCpi with 42 slots and 256-byte budgets v1",
        &transaction,
        3_768,
        46,
    );
}

#[test]
fn oversized_required_runtime_rejected_before_route_creation() {
    let d = dest();
    let mut lens = [OLD_TEMPLATE_SLOT_LIMIT / MAX_ACTION_IDXS; MAX_ACTION_IDXS];
    lens[0] += OLD_TEMPLATE_SLOT_LIMIT % MAX_ACTION_IDXS;
    let (ixs, actions) = verified_cpi_ixs(&d, &lens);
    let actions = with_budgets(&actions, &[339, 338, 338, 338]);
    assert_eq!(execution_envelope(&actions).bytes, 4_097);
    assert_eq!(
        validate_action_config(&actions).unwrap_err(),
        SraError::ExecutionTransactionTooLarge.into()
    );
    let ixs = with_runtime_lengths(&ixs, &[339, 338, 338, 338]);
    let error =
        build_v1_transaction(&d.payer, &[], &ixs, Hash::default(), DEFAULT_V1_CONFIG).unwrap_err();
    assert_eq!(
        error.to_string(),
        "v1 transaction is 4097 bytes; maximum is 4096"
    );
}

#[test]
fn destination_payload_exact_fit_v1() {
    let d = dest();
    let (ixs, actions) = verified_cpi_ixs(&d, &[12, 10, 10, 10]);
    let exact_actions = with_budgets(&actions, &[338, 338, 338, 338]);
    validate_action_config(&exact_actions).unwrap();
    assert_eq!(execution_envelope(&exact_actions).bytes, 4_096);
    let exact_ixs = with_runtime_lengths(&ixs, &[338, 338, 338, 338]);
    let exact = build_dest_v1_transaction(&d, &exact_ixs, &[]);
    assert_v1_shape("execute exact fit", &exact, 4_096, 46);

    let retry_tx = build_retry_v1_transaction(&d, &exact_ixs, &[338, 338, 338, 338]);
    assert_v1_shape("retry exact fit", &retry_tx, 4_096, 46);
}

#[test]
fn destination_max_inline_addresses_v1() {
    let d = dest();
    let (ixs, actions) = verified_cpi_ixs(&d, &[15, 15, 15, 15]);
    let actions = with_budgets(&actions, &[190, 190, 189, 189]);
    validate_action_config(&actions).unwrap();
    assert_eq!(execution_envelope(&actions).addresses, 64);
    assert_eq!(execution_envelope(&actions).bytes, 4_096);
    let ixs = with_runtime_lengths(&ixs, &[190, 190, 189, 189]);
    let transaction = build_dest_v1_transaction(&d, &ixs, &[]);
    assert_v1_shape("four actions at the address limit", &transaction, 4_096, 64);

    let retry_tx = build_retry_v1_transaction(&d, &ixs, &[190, 190, 189, 189]);
    assert_v1_shape("retry at the address limit", &retry_tx, 4_096, 64);

    let (ixs, actions) = verified_cpi_ixs(&d, &[16, 15, 15, 15]);
    let actions = with_budgets(&actions, &[0, 0, 0, 0]);
    assert_eq!(execution_envelope(&actions).addresses, 65);
    assert_eq!(
        validate_action_config(&actions).unwrap_err(),
        SraError::ExecutionTransactionTooLarge.into()
    );
    let ixs = with_runtime_lengths(&ixs, &[0, 0, 0, 0]);
    let message =
        compile_v1_message(&d.payer.pubkey(), &ixs, Hash::default(), DEFAULT_V1_CONFIG).unwrap();
    assert_eq!(message.account_keys.len(), 65);
    assert_eq!(message.validate(), Err(MessageError::TooManyAddresses));
}

#[test]
fn destination_single_action_large_payload_v1() {
    let d = dest();
    let (ixs, actions) = verified_cpi_ixs(&d, &[MAX_TEMPLATE_SLOTS]);
    let exact_actions = with_budgets(&actions, &[2_285]);
    validate_action_config(&exact_actions).unwrap();
    assert_eq!(execution_envelope(&exact_actions).bytes, 4_096);
    let exact_ixs = with_runtime_lengths(&ixs, &[2_285]);
    let transaction = build_dest_v1_transaction(&d, &exact_ixs, &[]);
    assert_v1_shape("single action large payload", &transaction, 4_096, 42);

    let over_ixs = with_runtime_lengths(&ixs, &[2_286]);
    let over_actions = with_budgets(&actions, &[2_286]);
    assert_eq!(
        validate_action_config(&over_actions).unwrap_err(),
        SraError::ExecutionTransactionTooLarge.into()
    );
    let error = build_v1_transaction(&d.payer, &[], &over_ixs, Hash::default(), DEFAULT_V1_CONFIG)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "v1 transaction is 4097 bytes; maximum is 4096"
    );
}

#[test]
fn destination_mixed_actions_exact_fit_v1() {
    let d = dest();
    let (mut ixs, mut actions) = verified_cpi_ixs(&d, &[MAX_TEMPLATE_SLOTS]);
    if let SolanaAction::VerifiedCpi { input_bps, .. } = &mut actions[0] {
        *input_bps = 5_000;
    }
    let recipient = Pubkey::new_unique();
    actions.push(SolanaAction::SplTransfer {
        recipient,
        amount_bps: 5_000,
    });
    ixs.last_mut()
        .unwrap()
        .accounts
        .push(AccountMeta::new(derive_ata(&recipient, &d.mint), false));

    let exact_actions = with_budgets(&actions, &[2_252]);
    validate_action_config(&exact_actions).unwrap();
    assert_eq!(execution_envelope(&exact_actions).bytes, 4_096);
    let exact_ixs = with_runtime_lengths(&ixs, &[2_252]);
    let transaction = build_dest_v1_transaction(&d, &exact_ixs, &[]);
    assert_v1_shape("mixed actions exact fit", &transaction, 4_096, 43);

    let over_actions = with_budgets(&actions, &[2_253]);
    assert_eq!(
        validate_action_config(&over_actions).unwrap_err(),
        SraError::ExecutionTransactionTooLarge.into()
    );
}

#[test]
fn dest_max_verified_cpi_v1_exceeds_limits() {
    let d = dest();
    let (ixs, action_config) = verified_cpi_ixs(&d, &[MAX_TEMPLATE_SLOTS; MAX_ACTION_IDXS]);
    assert_eq!(
        validate_action_config(&action_config).unwrap_err(),
        SraError::ExecutionTransactionTooLarge.into()
    );
    let message = compile_v1_message(&d.payer.pubkey(), &ixs, Hash::default(), DEFAULT_V1_CONFIG)
        .expect("compile maximum VerifiedCpi v1 message");
    let accounts = message.account_keys.len();
    let transaction =
        VersionedTransaction::try_new(VersionedMessage::V1(message.clone()), &[&d.payer])
            .expect("sign maximum VerifiedCpi v1 transaction");
    let size = serialized_v1_len(&transaction);

    println!("dest four VerifiedCpi v1: {size} bytes, {accounts} accounts");
    assert_eq!(size, 6_606);
    assert_eq!(accounts, 132);
    assert_eq!(message.validate(), Err(MessageError::TooManyAddresses));
    assert!(size > MAX_TRANSACTION_SIZE);
}

#[test]
fn dest_cctp_verify_finalize_v1_size() {
    use common::cctp::*;

    let d = dest();
    let nonce = FILL_ID;
    let message = sample_cctp_message(nonce, &d.route, &d.mint, AMOUNT, 4_000, 0).encode();
    let attestation = vec![0u8; 2 * 65];
    let (verified_fill, _) = derive_cctp_verified_fill_pda(&nonce);
    let ixs = vec![
        verify_cctp_mint_ix(&d.owner.pubkey(), &d.route, nonce, message, attestation),
        finalize_fill_ix(
            &d.payer.pubkey(),
            &d.route,
            d.route_config_hash,
            &verified_fill,
            nonce,
            &d.mint,
        ),
    ];
    let transaction = build_dest_v1_transaction(&d, &ixs, &[&d.owner]);

    assert_v1_shape("dest CCTP verify+finalize v1", &transaction, 1_308, 15);
}
