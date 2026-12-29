mod common;

use anchor_lang::error::ErrorCode;
use common::cctp::*;
use common::custody::*;
use common::*;
use libsecp256k1::SecretKey;
use solana_instruction::Instruction;
use solana_instruction_error::InstructionError;
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction_error::TransactionError;
use sra_cctp_adapter::CctpAdapterError;
use sra_common::{
    errors::SraError,
    seeds::SEED_VERIFIED_FILL,
    types::{CreateRouteParams, ExecutionStatus, ManageRouteParams, MinOut, SolanaAction},
};

const DEPOSIT: u64 = 4_000_000;
const FILL: [u8; 32] = [0x1f; 32];
const NOW: i64 = 2_000;
const MAX_FEE: u64 = 4_000;
const RECEIPT_EXISTS: TransactionError =
    TransactionError::InstructionError(0, InstructionError::Custom(0));

struct ExitRoute {
    payer: Keypair,
    owner: Keypair,
    mint: Pubkey,
    route: Pubkey,
    route_config_hash: [u8; 32],
    route_vault: Pubkey,
    execution_vault: Pubkey,
    owner_ata: Pubkey,
    recipient_ata: Pubkey,
}

fn setup(svm: &mut litesvm::LiteSVM) -> ExitRoute {
    let payer = funded_keypair(svm, 100 * SOL);
    let mint = create_mint(svm, &payer, &payer.pubkey(), 6);
    let recipient = Pubkey::new_unique();
    let recipient_ata = create_ata(svm, &payer, &recipient, &mint);
    setup_with(
        svm,
        payer,
        mint,
        42_161,
        vec![spl(recipient, 10_000)],
        recipient_ata,
    )
}

fn setup_with(
    svm: &mut litesvm::LiteSVM,
    payer: Keypair,
    mint: Pubkey,
    source_chain_id: u64,
    action_config: Vec<SolanaAction>,
    recipient_ata: Pubkey,
) -> ExitRoute {
    set_time(svm, NOW);
    let owner = funded_keypair(svm, 100 * SOL);
    let params = CreateRouteParams {
        source_chain_id,
        expected_mint: mint,
        action_config,
        salt: [0x7e; 32],
        allowed_adapters: vec![CCTP_ADAPTER_PROGRAM_ID],
        allowed_executors: vec![payer.pubkey()],
    };
    let route_config_hash = route_config_hash_for(&owner.pubkey(), &params);
    let (route, _) = derive_route_pda(&owner.pubkey(), &route_config_hash, &params.salt);
    send_ix(
        svm,
        create_route_ix_with_hash(
            &payer.pubkey(),
            &owner.pubkey(),
            route_config_hash,
            params,
            &[CCTP_ADAPTER_PROGRAM_ID],
        ),
        &payer,
        &[&owner],
    )
    .expect("create_route should succeed");
    let (execution_authority, _) = derive_execution_authority_pda(&route);
    let owner_ata = create_ata(svm, &payer, &owner.pubkey(), &mint);
    ExitRoute {
        route_vault: derive_ata(&route, &mint),
        execution_vault: derive_ata(&execution_authority, &mint),
        payer,
        owner,
        mint,
        route,
        route_config_hash,
        owner_ata,
        recipient_ata,
    }
}

impl ExitRoute {
    fn deposit(&self, svm: &mut litesvm::LiteSVM, amount: u64) {
        mint_to(
            svm,
            &self.payer,
            &self.payer,
            &self.mint,
            &self.route_vault,
            amount,
        );
    }

    fn exit_ix(&self, fill_id: [u8; 32], amount: u64) -> Instruction {
        recover_unverified_fill_ix(
            &self.payer.pubkey(),
            &self.owner.pubkey(),
            &self.route,
            fill_id,
            amount,
            &self.mint,
            &self.route_vault,
            &self.owner_ata,
        )
    }

    fn exit(&self, svm: &mut litesvm::LiteSVM, fill_id: [u8; 32], amount: u64) -> TxResult {
        send_ix(
            svm,
            self.exit_ix(fill_id, amount),
            &self.payer,
            &[&self.owner],
        )
    }

    fn exit_err(
        &self,
        svm: &mut litesvm::LiteSVM,
        fill_id: [u8; 32],
        amount: u64,
    ) -> TransactionError {
        self.exit(svm, fill_id, amount)
            .expect_err("the exit must be rejected")
            .err
    }

    fn receipt(&self, fill_id: &[u8; 32]) -> Pubkey {
        derive_fill_receipt_pda(&self.route, fill_id).0
    }

    fn custody(
        &self,
        svm: &litesvm::LiteSVM,
        fill_id: &[u8; 32],
    ) -> Vec<Option<solana_account::Account>> {
        accounts_snapshot(
            svm,
            &[
                self.route,
                self.route_vault,
                self.execution_vault,
                self.owner_ata,
                self.recipient_ata,
                self.receipt(fill_id),
            ],
        )
    }

    fn allow(&self, svm: &mut litesvm::LiteSVM, adapters: &[Pubkey]) {
        send_ix(
            svm,
            manage_route_ix(
                &self.owner.pubkey(),
                &self.route,
                ManageRouteParams {
                    pause: None,
                    adapters: Some(adapters.to_vec()),
                    executors: None,
                },
                adapters,
            ),
            &self.owner,
            &[],
        )
        .expect("manage_route should succeed");
    }

    fn pause(&self, svm: &mut litesvm::LiteSVM) {
        send_ix(
            svm,
            manage_route_ix(
                &self.owner.pubkey(),
                &self.route,
                ManageRouteParams {
                    pause: Some(true),
                    adapters: None,
                    executors: None,
                },
                &[],
            ),
            &self.owner,
            &[],
        )
        .expect("pause should succeed");
    }

    fn plant_evidence(
        &self,
        svm: &mut litesvm::LiteSVM,
        adapter: Pubkey,
        fill_id: [u8; 32],
        amount: u64,
    ) -> Pubkey {
        let (address, bump) = Pubkey::find_program_address(
            &[SEED_VERIFIED_FILL, adapter.as_ref(), &fill_id],
            &adapter,
        );
        let mut record = sample_verified_fill_data(self.route, self.mint, fill_id, amount);
        record.adapter = adapter;
        record.bump = bump;
        fabricate_verified_fill_at(svm, address, adapter, verified_fill_account_bytes(&record))
    }

    fn finalize(
        &self,
        svm: &mut litesvm::LiteSVM,
        verified_fill: &Pubkey,
        fill_id: [u8; 32],
    ) -> TxResult {
        send_ix(
            svm,
            finalize_fill_ix(
                &self.payer.pubkey(),
                &self.route,
                self.route_config_hash,
                verified_fill,
                fill_id,
                &self.mint,
            ),
            &self.payer,
            &[],
        )
    }

    fn execute(&self, svm: &mut litesvm::LiteSVM, fill_id: [u8; 32]) -> TxResult {
        send_ix(
            svm,
            execute_actions_ix(
                &self.payer.pubkey(),
                &self.route,
                fill_id,
                &self.mint,
                &[self.recipient_ata],
            ),
            &self.payer,
            &[],
        )
    }

    fn verify_cctp(
        &self,
        svm: &mut litesvm::LiteSVM,
        nonce: [u8; 32],
        attester: &SecretKey,
    ) -> TxResult {
        let message =
            sample_cctp_message(nonce, &self.route, &self.mint, DEPOSIT, MAX_FEE, 0).encode();
        let attestation = sign_attestation(&message, &[attester]);
        send_ix(
            svm,
            verify_cctp_mint_ix(
                &self.owner.pubkey(),
                &self.route,
                nonce,
                message,
                attestation,
            ),
            &self.payer,
            &[&self.owner],
        )
    }
}

#[test]
fn owner_withdraws_a_balance_no_adapter_can_verify() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    r.deposit(&mut svm, DEPOSIT);

    let meta = send_ix_with_meta(&mut svm, r.exit_ix(FILL, DEPOSIT), &r.payer, &[&r.owner])
        .expect("the owner exits the unverifiable balance");

    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
    assert_eq!(fetch_token_balance(&svm, &r.execution_vault), 0);
    let (receipt_address, bump) = derive_fill_receipt_pda(&r.route, &FILL);
    let receipt = fetch_fill_receipt(&svm, &receipt_address);
    assert_eq!(receipt.route, r.route);
    assert_eq!(receipt.fill_id, FILL);
    assert_eq!(receipt.amount, DEPOSIT);
    assert_eq!(receipt.expected_amount, DEPOSIT);
    assert_eq!(receipt.execution_status, ExecutionStatus::Recovered);
    assert_eq!(receipt.finalized_at, NOW);
    assert_eq!(receipt.bump, bump);
    let event: sra_handler::events::UnverifiedFillRecovered =
        extract_anchor_event(&meta.logs).expect("UnverifiedFillRecovered emitted");
    assert_eq!(event.route, r.route);
    assert_eq!(event.owner, r.owner.pubkey());
    assert_eq!(event.fill_id, FILL);
    assert_eq!(event.amount, DEPOSIT);
}

#[test]
fn the_exit_moves_exactly_the_named_amount() {
    const PART: u64 = 1_500_000;
    const OTHER_FILL: [u8; 32] = [0x2f; 32];
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    r.deposit(&mut svm, DEPOSIT);

    r.exit(&mut svm, FILL, PART)
        .expect("exit part of the balance");
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), PART);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), DEPOSIT - PART);

    for (amount, expected) in [
        (DEPOSIT - PART + 1, SraError::InsufficientVaultBalance),
        (0, SraError::NothingToRecover),
    ] {
        let before = r.custody(&svm, &OTHER_FILL);
        assert_eq!(
            r.exit_err(&mut svm, OTHER_FILL, amount),
            custom_error(expected)
        );
        assert_eq!(r.custody(&svm, &OTHER_FILL), before);
    }

    r.exit(&mut svm, OTHER_FILL, DEPOSIT - PART)
        .expect("exit the rest under another fill id");
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
}

#[test]
fn the_exit_works_while_the_route_is_paused() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    r.deposit(&mut svm, DEPOSIT);
    r.pause(&mut svm);

    send_ix(
        &mut svm,
        recover_unverified_fill_ix(
            &r.owner.pubkey(),
            &r.owner.pubkey(),
            &r.route,
            FILL,
            DEPOSIT,
            &r.mint,
            &r.route_vault,
            &r.owner_ata,
        ),
        &r.owner,
        &[],
    )
    .expect("a paused route still lets its owner out, paying for the receipt itself");

    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
}

#[test]
fn the_exit_reaches_route_mint_accounts_outside_the_associated_addresses() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    let token_program = anchor_spl::token::ID;
    let stray = create_token_account(&mut svm, &r.payer, &token_program, &r.mint, &r.route);
    let owner_account = create_token_account(
        &mut svm,
        &r.payer,
        &token_program,
        &r.mint,
        &r.owner.pubkey(),
    );
    mint_to(&mut svm, &r.payer, &r.payer, &r.mint, &stray, DEPOSIT);

    send_ix(
        &mut svm,
        recover_unverified_fill_ix(
            &r.payer.pubkey(),
            &r.owner.pubkey(),
            &r.route,
            FILL,
            DEPOSIT,
            &r.mint,
            &stray,
            &owner_account,
        ),
        &r.payer,
        &[&r.owner],
    )
    .expect("exit from a route-mint account the route controls");

    assert_eq!(fetch_token_balance(&svm, &owner_account), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &stray), 0);
}

#[test]
fn only_the_owner_exits_and_only_from_this_routes_accounts() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    r.deposit(&mut svm, DEPOSIT);
    mint_to(
        &mut svm,
        &r.payer,
        &r.payer,
        &r.mint,
        &r.execution_vault,
        DEPOSIT,
    );
    let stranger = funded_keypair(&mut svm, 100 * SOL);
    let stranger_ata = create_ata(&mut svm, &r.payer, &stranger.pubkey(), &r.mint);
    let stranger_route = create_sample_route(&mut svm, &r.payer, &stranger, r.mint, [0x51; 32]);
    let other_mint = create_mint(&mut svm, &r.payer, &r.payer.pubkey(), 6);
    let route_other = create_ata(&mut svm, &r.payer, &r.route, &other_mint);
    let owner_other = create_ata(&mut svm, &r.payer, &r.owner.pubkey(), &other_mint);
    mint_to(
        &mut svm,
        &r.payer,
        &r.payer,
        &other_mint,
        &route_other,
        DEPOSIT,
    );

    let exit = |owner: &Pubkey, route: &Pubkey, mint: &Pubkey, from: &Pubkey, to: &Pubkey| {
        recover_unverified_fill_ix(
            &r.payer.pubkey(),
            owner,
            route,
            FILL,
            DEPOSIT,
            mint,
            from,
            to,
        )
    };
    let owner = r.owner.pubkey();
    let mut unsigned = r.exit_ix(FILL, DEPOSIT);
    unsigned.accounts[1].is_signer = false;
    let mut foreign_receipt = exit(
        &stranger.pubkey(),
        &stranger_route,
        &r.mint,
        &derive_ata(&stranger_route, &r.mint),
        &stranger_ata,
    );
    foreign_receipt.accounts[3].pubkey = r.receipt(&FILL);

    let cases: Vec<(&str, Instruction, Option<&Keypair>, ErrorCode)> = vec![
        (
            "another wallet signs as the owner",
            exit(
                &stranger.pubkey(),
                &r.route,
                &r.mint,
                &r.route_vault,
                &stranger_ata,
            ),
            Some(&stranger),
            ErrorCode::ConstraintHasOne,
        ),
        (
            "the owner does not sign",
            unsigned,
            None,
            ErrorCode::AccountNotSigner,
        ),
        (
            "another route's owner names this route's vault",
            exit(
                &stranger.pubkey(),
                &stranger_route,
                &r.mint,
                &r.route_vault,
                &stranger_ata,
            ),
            Some(&stranger),
            ErrorCode::ConstraintTokenOwner,
        ),
        (
            "another route's owner names this route's receipt",
            foreign_receipt,
            Some(&stranger),
            ErrorCode::ConstraintSeeds,
        ),
        (
            "the payout account belongs to another wallet",
            exit(&owner, &r.route, &r.mint, &r.route_vault, &stranger_ata),
            Some(&r.owner),
            ErrorCode::ConstraintTokenOwner,
        ),
        (
            "the source is the execution vault",
            exit(&owner, &r.route, &r.mint, &r.execution_vault, &r.owner_ata),
            Some(&r.owner),
            ErrorCode::ConstraintTokenOwner,
        ),
        (
            "the mint is not the route mint",
            exit(&owner, &r.route, &other_mint, &route_other, &owner_other),
            Some(&r.owner),
            ErrorCode::ConstraintAddress,
        ),
        (
            "the source holds another mint",
            exit(&owner, &r.route, &r.mint, &route_other, &r.owner_ata),
            Some(&r.owner),
            ErrorCode::ConstraintTokenMint,
        ),
        (
            "the vault is named as its own payout account",
            exit(&owner, &r.route, &r.mint, &r.route_vault, &r.route_vault),
            Some(&r.owner),
            ErrorCode::ConstraintDuplicateMutableAccount,
        ),
    ];

    for (label, ix, signer, expected) in cases {
        let watched = [
            r.route,
            r.route_vault,
            r.execution_vault,
            r.owner_ata,
            stranger_ata,
            route_other,
            owner_other,
            r.receipt(&FILL),
            derive_fill_receipt_pda(&stranger_route, &FILL).0,
        ];
        let before = accounts_snapshot(&svm, &watched);
        let signers: Vec<&Keypair> = signer.into_iter().collect();
        let err = send_ix(&mut svm, ix, &r.payer, &signers)
            .expect_err(label)
            .err;
        assert_eq!(err, anchor_error(expected), "{label}");
        assert_eq!(accounts_snapshot(&svm, &watched), before, "{label}");
    }
}

#[test]
fn an_existing_receipt_blocks_the_exit_and_nothing_moves() {
    for planted in [
        ExecutionStatus::Finalized,
        ExecutionStatus::ActionsFailed,
        ExecutionStatus::ActionsSucceeded,
        ExecutionStatus::Recovered,
    ] {
        let mut svm = setup_svm();
        let r = setup(&mut svm);
        r.deposit(&mut svm, DEPOSIT);
        seed_fill_receipt_with_status(&mut svm, &r.route, FILL, DEPOSIT, planted.clone());
        let before = r.custody(&svm, &FILL);

        assert_eq!(r.exit_err(&mut svm, FILL, DEPOSIT), RECEIPT_EXISTS);

        assert_eq!(r.custody(&svm, &FILL), before);
        assert_eq!(status(&svm, &r.receipt(&FILL)), planted);
    }
}

#[test]
fn an_exited_fill_id_is_closed_to_every_other_instruction() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    r.deposit(&mut svm, 2 * DEPOSIT);
    r.exit(&mut svm, FILL, DEPOSIT)
        .expect("exit under the fill id");
    mint_to(
        &mut svm,
        &r.payer,
        &r.payer,
        &r.mint,
        &r.execution_vault,
        DEPOSIT,
    );
    let second_adapter = deploy_extra_adapter(&mut svm);
    r.allow(&mut svm, &[CCTP_ADAPTER_PROGRAM_ID, second_adapter]);
    let evidence = r.plant_evidence(&mut svm, second_adapter, FILL, DEPOSIT);

    let attempts: Vec<(&str, TxResult, TransactionError)> = {
        let before = r.custody(&svm, &FILL);
        let mut attempts = Vec::new();
        attempts.push((
            "finalize",
            r.finalize(&mut svm, &evidence, FILL),
            RECEIPT_EXISTS,
        ));
        assert_eq!(r.custody(&svm, &FILL), before);
        attempts.push((
            "execute",
            r.execute(&mut svm, FILL),
            custom_error(SraError::InvalidExecutionStatus),
        ));
        assert_eq!(r.custody(&svm, &FILL), before);
        attempts.push((
            "retry",
            send_ix(
                &mut svm,
                retry_actions_ix(
                    &r.owner.pubkey(),
                    &r.route,
                    FILL,
                    &r.mint,
                    &[r.recipient_ata],
                ),
                &r.payer,
                &[&r.owner],
            ),
            custom_error(SraError::InvalidExecutionStatus),
        ));
        assert_eq!(r.custody(&svm, &FILL), before);
        attempts.push((
            "recover",
            send_ix(
                &mut svm,
                recover_funds_ix(&r.owner.pubkey(), &r.route, &FILL, &r.mint, &r.owner_ata),
                &r.payer,
                &[&r.owner],
            ),
            custom_error(SraError::InvalidExecutionStatus),
        ));
        assert_eq!(r.custody(&svm, &FILL), before);
        attempts.push(("exit again", r.exit(&mut svm, FILL, 1), RECEIPT_EXISTS));
        assert_eq!(r.custody(&svm, &FILL), before);
        attempts
    };

    for (label, result, expected) in attempts {
        assert_eq!(result.expect_err(label).err, expected, "{label}");
    }
    assert_eq!(status(&svm, &r.receipt(&FILL)), ExecutionStatus::Recovered);
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
}

#[test]
fn a_finalized_fill_id_cannot_be_exited() {
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    let second_adapter = deploy_extra_adapter(&mut svm);
    r.allow(&mut svm, &[CCTP_ADAPTER_PROGRAM_ID, second_adapter]);
    r.deposit(&mut svm, DEPOSIT);
    let evidence = r.plant_evidence(&mut svm, second_adapter, FILL, DEPOSIT);
    r.finalize(&mut svm, &evidence, FILL)
        .expect("finalize the verified fill");
    r.deposit(&mut svm, DEPOSIT);
    let before = r.custody(&svm, &FILL);

    assert_eq!(r.exit_err(&mut svm, FILL, DEPOSIT), RECEIPT_EXISTS);

    assert_eq!(r.custody(&svm, &FILL), before);
    assert_eq!(status(&svm, &r.receipt(&FILL)), ExecutionStatus::Finalized);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.execution_vault), DEPOSIT);
}

#[test]
fn late_evidence_for_an_exited_deposit_cannot_spend_the_next_deposit() {
    const FIRST: [u8; 32] = [0x01; 32];
    const SECOND: [u8; 32] = [0x02; 32];
    let mut svm = setup_svm();
    let r = setup(&mut svm);
    let (signer, signer_address) = test_attester();
    let rotated = SecretKey::parse(&[0x43; 32]).expect("valid test secret key");

    r.deposit(&mut svm, DEPOSIT);
    plant_used_nonce(&mut svm, FIRST, true);
    plant_transmitter_state(&mut svm, 1, vec![attester_address(&rotated)]);
    let err = r
        .verify_cctp(&mut svm, FIRST, &signer)
        .expect_err("the first mint's attestation predates the signer change")
        .err;
    assert_eq!(
        err,
        TransactionError::InstructionError(
            0,
            InstructionError::Custom(CctpAdapterError::InvalidAttestation.into())
        )
    );
    r.exit(&mut svm, FIRST, DEPOSIT)
        .expect("the owner exits the first mint under its bridge id");
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);

    r.deposit(&mut svm, DEPOSIT);
    plant_used_nonce(&mut svm, SECOND, true);
    plant_transmitter_state(&mut svm, 1, vec![signer_address]);
    r.verify_cctp(&mut svm, FIRST, &signer)
        .expect("the first mint verifies once its signer is restored");
    let err = r
        .finalize(&mut svm, &derive_cctp_verified_fill_pda(&FIRST).0, FIRST)
        .expect_err("the first mint was already withdrawn")
        .err;
    assert_eq!(err, RECEIPT_EXISTS);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), DEPOSIT);

    r.verify_cctp(&mut svm, SECOND, &signer)
        .expect("the second mint verifies");
    r.finalize(&mut svm, &derive_cctp_verified_fill_pda(&SECOND).0, SECOND)
        .expect("the second mint finalizes against its own balance");
    r.execute(&mut svm, SECOND)
        .expect("the second mint's actions run");

    assert_eq!(status(&svm, &r.receipt(&FIRST)), ExecutionStatus::Recovered);
    assert_eq!(
        status(&svm, &r.receipt(&SECOND)),
        ExecutionStatus::ActionsSucceeded
    );
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.recipient_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
    assert_eq!(fetch_token_balance(&svm, &r.execution_vault), 0);
}

#[test]
fn unsupported_cctp_origin_still_has_an_owner_exit() {
    let mut svm = setup_svm();
    let payer = funded_keypair(&mut svm, 100 * SOL);
    let mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let recipient = Pubkey::new_unique();
    let recipient_ata = create_ata(&mut svm, &payer, &recipient, &mint);
    let r = setup_with(
        &mut svm,
        payer,
        mint,
        143,
        vec![spl(recipient, 10_000)],
        recipient_ata,
    );
    let (signer, signer_address) = test_attester();
    r.deposit(&mut svm, DEPOSIT);
    plant_used_nonce(&mut svm, FILL, true);
    plant_transmitter_state(&mut svm, 1, vec![signer_address]);
    let mut message = sample_cctp_message(FILL, &r.route, &r.mint, DEPOSIT, MAX_FEE, 0);
    message.source_domain = 15;
    let message = message.encode();
    let attestation = sign_attestation(&message, &[&signer]);
    let err = send_ix(
        &mut svm,
        verify_cctp_mint_ix(&r.owner.pubkey(), &r.route, FILL, message, attestation),
        &r.payer,
        &[&r.owner],
    )
    .expect_err("the CCTP adapter cannot map the origin chain")
    .err;
    assert_eq!(
        err,
        TransactionError::InstructionError(
            0,
            InstructionError::Custom(CctpAdapterError::SourceDomainMismatch.into())
        )
    );
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), DEPOSIT);
    assert!(svm.get_account(&r.receipt(&FILL)).is_none());

    r.exit(&mut svm, FILL, DEPOSIT)
        .expect("the owner exits a balance the adapter cannot verify");
    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
    assert_eq!(status(&svm, &r.receipt(&FILL)), ExecutionStatus::Recovered);
}

#[test]
fn the_route_signs_whatever_its_action_list_and_allow_list_history() {
    let mut svm = setup_svm();
    let payer = funded_keypair(&mut svm, 100 * SOL);
    let mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let output_mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let recipient = Pubkey::new_unique();
    let recipient_ata = create_ata(&mut svm, &payer, &recipient, &mint);
    let action_config = vec![
        SolanaAction::VerifiedCpi {
            program_id: mock_swap::ID,
            input_mint: mint,
            input_bps: 6_000,
            max_inner_data_len: 256,
            account_template: mock_swap_template(),
            output_mint,
            min_out: MinOut::SignedQuote {
                quoter: Pubkey::new_unique(),
            },
            allow_permissioned_output: false,
        },
        spl(recipient, 4_000),
    ];
    let r = setup_with(&mut svm, payer, mint, 42_161, action_config, recipient_ata);
    let extra = deploy_extra_adapter(&mut svm);
    r.allow(
        &mut svm,
        &[CCTP_ADAPTER_PROGRAM_ID, ADAPTER_PROGRAM_ID, extra],
    );
    r.allow(&mut svm, &[CCTP_ADAPTER_PROGRAM_ID]);
    r.deposit(&mut svm, DEPOSIT);

    r.exit(&mut svm, FILL, DEPOSIT)
        .expect("the route signs from its stored configuration");

    assert_eq!(fetch_token_balance(&svm, &r.owner_ata), DEPOSIT);
    assert_eq!(fetch_token_balance(&svm, &r.route_vault), 0);
}
