mod common;

use anchor_lang::error::ErrorCode;
use common::cctp::*;
use common::*;
use libsecp256k1::SecretKey;
use litesvm::types::{FailedTransactionMetadata, TransactionMetadata};
use litesvm::LiteSVM;
use solana_instruction::{AccountMeta, Instruction};
use solana_instruction_error::InstructionError;
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_transaction_error::TransactionError;
use sra_cctp_adapter::events::{CctpMintVerified, ReceivedAsRouteCaller};
use sra_cctp_adapter::utils::message::TestBurnMessage;
use sra_cctp_adapter::CctpAdapterError;
use sra_common::constants::{
    CCTP_MESSAGE_TRANSMITTER_V2_ID, CCTP_TOKEN_MESSENGER_MINTER_V2_ID, FINALITY_THRESHOLD_FAST,
};
use sra_common::errors::SraError;
use sra_common::types::{ExecutionStatus, ManageRouteParams};
use std::str::FromStr;

const AMOUNT: u64 = 4_000_000;
const MAX_FEE: u64 = 4_000;
const CUSTODY: u64 = 100_000_000;
const SOURCE_CHAIN_ID: u64 = 42_161;
const NONCE: [u8; 32] = [0x77; 32];
const ETHEREUM_CCTP_DOMAIN: u32 = 0;
const SYSTEM_PROGRAM_ACCOUNT_IN_USE: u32 = 0;
const DEST_CU_BUDGET: u32 = SOURCE_CU_BUDGET;

type TxResult = Result<TransactionMetadata, Box<FailedTransactionMetadata>>;

fn custom(code: u32) -> TransactionError {
    TransactionError::InstructionError(0, InstructionError::Custom(code))
}

fn adapter_error(err: CctpAdapterError) -> TransactionError {
    custom(err.into())
}

fn minter_error(err: mock_cctp::TokenMessengerError) -> TransactionError {
    custom(err.into())
}

fn failing_program(logs: &[String]) -> Pubkey {
    logs.iter()
        .find_map(|log| {
            let (id, outcome) = log.strip_prefix("Program ")?.split_once(' ')?;
            outcome
                .starts_with("failed")
                .then(|| Pubkey::from_str(id).unwrap())
        })
        .expect("a program failure is logged")
}

fn sorted_attesters(a: SecretKey, b: SecretKey) -> [SecretKey; 2] {
    if attester_address(&a).to_bytes() < attester_address(&b).to_bytes() {
        [a, b]
    } else {
        [b, a]
    }
}

fn two_attesters() -> [SecretKey; 2] {
    sorted_attesters(
        SecretKey::parse(&[0x42; 32]).unwrap(),
        SecretKey::parse(&[0x43; 32]).unwrap(),
    )
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    route_vault: u64,
    custody: u64,
    fee_recipient: u64,
    nonce_used: bool,
    fill_recorded: bool,
}

struct Dest {
    payer: Keypair,
    owner: Keypair,
    mint: Pubkey,
    route: Pubkey,
    route_config_hash: [u8; 32],
    route_vault: Pubkey,
    fee_recipient_token_account: Pubkey,
    attester: SecretKey,
}

fn setup(svm: &mut LiteSVM) -> Dest {
    let payer = funded_keypair(svm, 100 * SOL);
    let owner = funded_keypair(svm, SOL);
    let mint = create_mint(svm, &payer, &payer.pubkey(), 6);
    let (route, route_config_hash) =
        create_cctp_route_with_hash(svm, &payer, &owner, mint, [0x2A; 32]);
    let (attester, attester_addr) = test_attester();
    plant_transmitter_state(svm, 1, vec![attester_addr]);
    let fee_recipient_token_account = plant_cctp_minter(svm, &payer, &payer, &mint, CUSTODY);
    Dest {
        route_vault: derive_ata(&route, &mint),
        payer,
        owner,
        mint,
        route,
        route_config_hash,
        fee_recipient_token_account,
        attester,
    }
}

impl Dest {
    fn message(&self) -> TestBurnMessage {
        sample_cctp_message(NONCE, &self.route, &self.mint, AMOUNT, MAX_FEE, 0)
    }

    fn bound_message(&self) -> TestBurnMessage {
        let mut message = self.message();
        message.destination_caller = derive_cctp_route_caller(&self.route);
        message
    }

    fn accounts(&self) -> sra_cctp_adapter::accounts::ReceiveCctpMint {
        self.accounts_for(&self.route)
    }

    fn accounts_for(&self, route: &Pubkey) -> sra_cctp_adapter::accounts::ReceiveCctpMint {
        receive_cctp_mint_accounts(
            &self.payer.pubkey(),
            route,
            &self.mint,
            &NONCE,
            self.fee_recipient_token_account,
        )
    }

    fn sign(&self, bytes: &[u8]) -> Vec<u8> {
        sign_attestation(bytes, &[&self.attester])
    }

    fn receive_ix(&self, message: &TestBurnMessage) -> Instruction {
        let bytes = message.encode();
        let attestation = self.sign(&bytes);
        receive_cctp_mint_ix(&self.accounts(), bytes, attestation)
    }

    fn receive(&self, svm: &mut LiteSVM, message: &TestBurnMessage) -> TxResult {
        send_ix_with_meta(svm, self.receive_ix(message), &self.payer, &[])
    }

    fn third_party_receive_ix(&self, bytes: Vec<u8>, attestation: Vec<u8>) -> Instruction {
        circle_receive_message_ix(&self.accounts(), self.payer.pubkey(), bytes, attestation)
    }

    fn route_caller_receive_ix(&self, message: &TestBurnMessage) -> Instruction {
        let bytes = message.encode();
        let attestation = self.sign(&bytes);
        circle_receive_message_ix(
            &self.accounts(),
            derive_cctp_route_caller(&self.route),
            bytes,
            attestation,
        )
    }

    fn verify(&self, svm: &mut LiteSVM, bytes: Vec<u8>, attestation: Vec<u8>) -> TxResult {
        send_ix_with_meta(
            svm,
            verify_cctp_mint_ix(&self.owner.pubkey(), &self.route, NONCE, bytes, attestation),
            &self.payer,
            &[&self.owner],
        )
    }

    fn finalize(&self, svm: &mut LiteSVM) -> TxResult {
        send_ix_with_meta(svm, self.finalize_ix(), &self.payer, &[])
    }

    fn finalize_ix(&self) -> Instruction {
        finalize_fill_ix(
            &self.payer.pubkey(),
            &self.route,
            self.route_config_hash,
            &derive_cctp_verified_fill_pda(&NONCE).0,
            NONCE,
            &self.mint,
        )
    }

    fn assert_finalized(&self, svm: &LiteSVM) {
        let (fill_receipt, _) = derive_fill_receipt_pda(&self.route, &NONCE);
        assert_eq!(status(svm, &fill_receipt), ExecutionStatus::Finalized);
    }

    fn snapshot(&self, svm: &LiteSVM) -> Snapshot {
        let exists = |address: &Pubkey| {
            svm.get_account(address)
                .is_some_and(|account| !account.data.is_empty())
        };
        Snapshot {
            route_vault: fetch_token_balance(svm, &self.route_vault),
            custody: fetch_token_balance(svm, &self.accounts().custody_token_account),
            fee_recipient: fetch_token_balance(svm, &self.fee_recipient_token_account),
            nonce_used: exists(&derive_used_nonce_pda(&NONCE)),
            fill_recorded: exists(&derive_cctp_verified_fill_pda(&NONCE).0),
        }
    }

    fn assert_rejected(
        &self,
        svm: &mut LiteSVM,
        ix: Instruction,
        signers: &[&Keypair],
        expected: TransactionError,
        raised_by: Pubkey,
    ) {
        let before = self.snapshot(svm);
        let failure = send_ix_with_meta(svm, ix, &self.payer, signers)
            .expect_err("instruction must be rejected");
        assert_eq!(failure.err, expected);
        assert_eq!(failing_program(&failure.meta.logs), raised_by);
        assert_eq!(self.snapshot(svm), before);
    }

    fn pause_route(&self, svm: &mut LiteSVM) {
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
            &self.payer,
            &[&self.owner],
        )
        .expect("pause should succeed");
        assert!(fetch_route(svm, &self.route).paused);
    }
}

#[path = "receive_cctp_mint/atomic.rs"]
mod atomic;
#[path = "receive_cctp_mint/budget.rs"]
mod budget;
#[path = "receive_cctp_mint/owner_relay.rs"]
mod owner_relay;
#[path = "receive_cctp_mint/third_party.rs"]
mod third_party;
