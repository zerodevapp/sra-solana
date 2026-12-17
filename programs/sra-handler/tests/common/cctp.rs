//! CCTP destination-leg test helpers.
//!
//! Circle's state is planted directly (`set_account` with the real program id
//! as owner) and attestations are signed with a dev secp256k1 key. Messages
//! come from the adapter's own `TestBurnMessage` encoder, pinned to the
//! readers by the adapter's golden-vector test. `verify_cctp_mint` only reads
//! the planted accounts; `receive_cctp_mint` and direct receives execute
//! against the verifying `mock-cctp-transmitter` and `mock-cctp` programs
//! loaded at Circle's program ids.

use anchor_lang::{
    AccountDeserialize, AccountSerialize, AnchorSerialize, InstructionData, ToAccountMetas,
};
use libsecp256k1::{sign, Message, PublicKey, SecretKey};
use litesvm::LiteSVM;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_program::keccak;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_system_interface::program as system_program;
use sra_cctp_adapter::utils::cctp_state::{
    MessageTransmitterState, UsedNonce, MESSAGE_TRANSMITTER_DISCRIMINATOR, USED_NONCE_DISCRIMINATOR,
};
use sra_cctp_adapter::utils::message::TestBurnMessage;
use sra_common::{
    constants::{
        CCTP_MESSAGE_TRANSMITTER_V2_ID, CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
        FINALITY_THRESHOLD_FINALIZED, SOLANA_CCTP_DOMAIN,
    },
    instruction_data::encode_anchor_instruction_data,
    seeds::{SEED_CCTP_ROUTE_CALLER, SEED_VERIFIED_FILL},
};

use super::*;

/// The live mainnet transmitter's message-format version — planted states and
/// sample messages carry it so header checks mirror production.
pub const CCTP_HEADER_VERSION: u32 = 1;
/// Arbitrum's CCTP domain: the sample route's bound source chain (42_161).
pub const ARBITRUM_CCTP_DOMAIN: u32 = 3;

pub fn derive_transmitter_state_pda() -> Pubkey {
    Pubkey::find_program_address(&[b"message_transmitter"], &CCTP_MESSAGE_TRANSMITTER_V2_ID).0
}

pub fn derive_used_nonce_pda(nonce: &[u8; 32]) -> Pubkey {
    Pubkey::find_program_address(&[b"used_nonce", nonce], &CCTP_MESSAGE_TRANSMITTER_V2_ID).0
}

pub fn derive_cctp_verified_fill_pda(nonce: &[u8; 32]) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[SEED_VERIFIED_FILL, CCTP_ADAPTER_PROGRAM_ID.as_ref(), nonce],
        &CCTP_ADAPTER_PROGRAM_ID,
    )
}

/// Circle `MessageTransmitterError` codes (6000 + enum index at
/// `circlefin/solana-cctp-contracts@ec16e95`), raised by the mock under the
/// same numbers. They overlap the handler's own 6000 range, so assertions on
/// them must also name the failing program.
pub const CIRCLE_INVALID_DESTINATION_CALLER: u32 = 6014;
pub const CIRCLE_INVALID_RECIPIENT_PROGRAM: u32 = 6021;
pub const CIRCLE_INVALID_SIGNATURE_ORDER_OR_DUPE: u32 = 6026;
pub const CIRCLE_INVALID_ATTESTER_SIGNATURE: u32 = 6027;
pub const CIRCLE_INVALID_ATTESTATION_LENGTH: u32 = 6028;

fn sample_remote_token_messenger() -> [u8; 32] {
    evm_bytes32(0x51)
}

fn sample_burn_token() -> [u8; 32] {
    evm_bytes32(0x52)
}

pub fn derive_cctp_route_caller(route: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[SEED_CCTP_ROUTE_CALLER, route.as_ref()],
        &CCTP_ADAPTER_PROGRAM_ID,
    )
    .0
}

fn minter_pda(seeds: &[&[u8]]) -> (Pubkey, u8) {
    Pubkey::find_program_address(seeds, &CCTP_TOKEN_MESSENGER_MINTER_V2_ID)
}

fn event_authority(program: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"__event_authority"], program).0
}

/// The deterministic dev attester: a secp256k1 key plus its EVM address in
/// the `enabled_attesters` wire format.
pub fn test_attester() -> (SecretKey, Pubkey) {
    let secret = SecretKey::parse(&[0x42; 32]).expect("valid test secret key");
    let address = attester_address(&secret);
    (secret, address)
}

/// The EVM address of a secp256k1 key, exactly as the adapter recovers it:
/// last 20 bytes of `keccak(uncompressed pubkey)`, left-zero-padded to 32.
pub fn attester_address(secret: &SecretKey) -> Pubkey {
    let pubkey = PublicKey::from_secret_key(secret).serialize();
    let mut address = keccak::hash(&pubkey[1..]).to_bytes();
    address[..12].fill(0);
    Pubkey::new_from_array(address)
}

/// Concatenated 65-byte `r ‖ s ‖ v` signatures over `keccak(message)`, in the
/// key order given — callers wanting a valid multi-sig attestation must pass
/// keys pre-sorted by [`attester_address`].
pub fn sign_attestation(message: &[u8], keys: &[&SecretKey]) -> Vec<u8> {
    let hash = keccak::hash(message);
    let mut out = Vec::with_capacity(65 * keys.len());
    for secret in keys {
        let (signature, recovery_id) = sign(&Message::parse(&hash.to_bytes()), secret);
        out.extend_from_slice(&signature.serialize());
        out.push(recovery_id.serialize() + 27);
    }
    out
}

fn plant_account(svm: &mut LiteSVM, address: Pubkey, owner: Pubkey, data: Vec<u8>) {
    svm.set_account(
        address,
        solana_account::Account {
            lamports: svm.minimum_balance_for_rent_exemption(data.len()),
            data,
            owner,
            executable: false,
            rent_epoch: 0,
        },
    )
    .unwrap();
}

/// Plant the transmitter state PDA, owned by the transmitter program id.
/// Non-attester fields mirror the live mainnet account.
pub fn plant_transmitter_state(
    svm: &mut LiteSVM,
    signature_threshold: u32,
    enabled_attesters: Vec<Pubkey>,
) {
    let state = MessageTransmitterState {
        owner: Pubkey::new_unique(),
        pending_owner: Pubkey::default(),
        attester_manager: Pubkey::new_unique(),
        pauser: Pubkey::new_unique(),
        paused: false,
        local_domain: SOLANA_CCTP_DOMAIN,
        version: CCTP_HEADER_VERSION,
        signature_threshold,
        enabled_attesters,
        max_message_body_size: 8192,
    };
    let mut data = MESSAGE_TRANSMITTER_DISCRIMINATOR.to_vec();
    state.serialize(&mut data).unwrap();
    plant_account(
        svm,
        derive_transmitter_state_pda(),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
        data,
    );
}

/// Plant the per-nonce mint receipt `receive_message` would have created.
pub fn plant_used_nonce(svm: &mut LiteSVM, nonce: [u8; 32], is_used: bool) {
    let mut data = USED_NONCE_DISCRIMINATOR.to_vec();
    UsedNonce { is_used }.serialize(&mut data).unwrap();
    plant_account(
        svm,
        derive_used_nonce_pda(&nonce),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
        data,
    );
}

fn plant_anchor_account<T: AccountSerialize>(svm: &mut LiteSVM, address: Pubkey, account: &T) {
    let mut data = Vec::new();
    account.try_serialize(&mut data).unwrap();
    plant_account(svm, address, CCTP_TOKEN_MESSENGER_MINTER_V2_ID, data);
}

/// The `(remote_token_messenger, token_pair)` PDAs Circle keys by source
/// domain (and, for the pair, the sample burn token).
pub fn cctp_remote_accounts(remote_domain: u32) -> (Pubkey, Pubkey) {
    cctp_remote_accounts_for(remote_domain, &sample_burn_token())
}

pub fn cctp_remote_accounts_for(remote_domain: u32, remote_token: &[u8; 32]) -> (Pubkey, Pubkey) {
    let domain = remote_domain.to_string();
    (
        minter_pda(&[b"remote_token_messenger", domain.as_bytes()]).0,
        minter_pda(&[b"token_pair", domain.as_bytes(), remote_token]).0,
    )
}

/// Register `remote_domain` with the planted minter: the sample sender as its
/// token messenger and the sample burn token paired with `mint`.
pub fn plant_cctp_remote(svm: &mut LiteSVM, mint: &Pubkey, remote_domain: u32) {
    let domain = remote_domain.to_string();
    let (remote_token_messenger, _) = cctp_remote_accounts(remote_domain);
    let (token_pair, token_pair_bump) =
        minter_pda(&[b"token_pair", domain.as_bytes(), &sample_burn_token()]);
    plant_anchor_account(
        svm,
        remote_token_messenger,
        &mock_cctp::RemoteTokenMessenger {
            domain: remote_domain,
            token_messenger: Pubkey::new_from_array(sample_remote_token_messenger()),
        },
    );
    plant_anchor_account(
        svm,
        token_pair,
        &mock_cctp::TokenPair {
            remote_domain,
            remote_token: Pubkey::new_from_array(sample_burn_token()),
            local_token: minter_pda(&[b"local_token", mint.as_ref()]).0,
            bump: token_pair_bump,
        },
    );
}

/// Plant Circle's TokenMessengerMinter state for `mint` as the local token of
/// [`sample_cctp_message`]'s source domain, sender and burn token, with a
/// custody account holding `custody_balance`. Returns the fee recipient's
/// token account.
pub fn plant_cctp_minter(
    svm: &mut LiteSVM,
    payer: &Keypair,
    mint_authority: &Keypair,
    mint: &Pubkey,
    custody_balance: u64,
) -> Pubkey {
    use solana_program::program_pack::Pack;

    let fee_recipient = Pubkey::new_unique();
    let (token_minter, token_minter_bump) = minter_pda(&[b"token_minter"]);
    let (local_token, local_token_bump) = minter_pda(&[b"local_token", mint.as_ref()]);
    let (custody, custody_bump) = minter_pda(&[b"custody", mint.as_ref()]);

    plant_anchor_account(
        svm,
        minter_pda(&[b"token_messenger"]).0,
        &mock_cctp::TokenMessenger {
            denylister: Pubkey::new_unique(),
            owner: Pubkey::new_unique(),
            pending_owner: Pubkey::default(),
            message_body_version: 1,
            authority_bump: 0,
            fee_recipient,
            min_fee_controller: Pubkey::new_unique(),
            min_fee: 0,
        },
    );
    plant_cctp_remote(svm, mint, ARBITRUM_CCTP_DOMAIN);
    plant_anchor_account(
        svm,
        token_minter,
        &mock_cctp::TokenMinter {
            token_controller: Pubkey::new_unique(),
            pauser: Pubkey::new_unique(),
            paused: false,
            bump: token_minter_bump,
        },
    );
    plant_anchor_account(
        svm,
        local_token,
        &mock_cctp::LocalToken {
            custody,
            mint: *mint,
            burn_limit_per_message: u64::MAX,
            messages_sent: 0,
            messages_received: 0,
            amount_sent: 0,
            amount_received: 0,
            bump: local_token_bump,
            custody_bump,
        },
    );

    let mut custody_data = vec![0u8; SplTokenAccount::LEN];
    SplTokenAccount {
        mint: *mint,
        owner: token_minter,
        state: litesvm_token::spl_token::state::AccountState::Initialized,
        ..Default::default()
    }
    .pack_into_slice(&mut custody_data);
    plant_account(svm, custody, TOKEN_PROGRAM_ID, custody_data);
    mint_to(svm, payer, mint_authority, mint, &custody, custody_balance);

    create_ata(svm, payer, &fee_recipient, mint)
}

/// A burn message bound to `route`/`mint` with live-mainnet-shaped defaults:
/// version-1 header and body, Arbitrum → Solana, recipient = the
/// TokenMessengerMinter, `mint_recipient` = the route vault ATA,
/// permissionless `destination_caller`. Tests mutate fields for reject cases.
pub fn sample_cctp_message(
    nonce: [u8; 32],
    route: &Pubkey,
    mint: &Pubkey,
    amount: u64,
    max_fee: u64,
    fee_executed: u64,
) -> TestBurnMessage {
    TestBurnMessage {
        version: CCTP_HEADER_VERSION,
        source_domain: ARBITRUM_CCTP_DOMAIN,
        destination_domain: SOLANA_CCTP_DOMAIN,
        nonce,
        sender: sample_remote_token_messenger(),
        recipient: CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
        destination_caller: Pubkey::default(),
        min_finality_threshold: FINALITY_THRESHOLD_FINALIZED,
        finality_threshold_executed: FINALITY_THRESHOLD_FINALIZED,
        body_version: 1,
        burn_token: sample_burn_token(),
        mint_recipient: derive_ata(route, mint),
        message_sender: evm_bytes32(0x53),
        amount,
        max_fee,
        fee_executed,
        expiration_block: 0,
        hook_data: vec![],
    }
}

/// Build a `verify_cctp_mint` instruction. The transmitter, used-nonce, and
/// verified-fill accounts are all derived from the real seeds, exactly as the
/// on-chain constraints require.
pub fn verify_cctp_mint_ix(
    payer: &Pubkey,
    route: &Pubkey,
    nonce: [u8; 32],
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Instruction {
    Instruction {
        program_id: CCTP_ADAPTER_PROGRAM_ID,
        accounts: sra_cctp_adapter::accounts::VerifyCctpMint {
            payer: *payer,
            message_transmitter: derive_transmitter_state_pda(),
            used_nonce: derive_used_nonce_pda(&nonce),
            route: *route,
            verified_fill: derive_cctp_verified_fill_pda(&nonce).0,
            system_program: system_program::ID,
        }
        .to_account_metas(None),
        data: sra_cctp_adapter::instruction::VerifyCctpMint {
            nonce,
            message,
            attestation,
        }
        .data(),
    }
}

/// Accounts for `receive_cctp_mint` on `route`, derived from Circle's seeds for
/// [`plant_cctp_minter`]'s state. `fee_recipient_token_account` is the one
/// account that helper returns. Tests overwrite single fields for reject cases.
pub fn receive_cctp_mint_accounts(
    payer: &Pubkey,
    route: &Pubkey,
    mint: &Pubkey,
    nonce: &[u8; 32],
    fee_recipient_token_account: Pubkey,
) -> sra_cctp_adapter::accounts::ReceiveCctpMint {
    receive_cctp_mint_accounts_for(
        payer,
        route,
        mint,
        nonce,
        fee_recipient_token_account,
        ARBITRUM_CCTP_DOMAIN,
        &sample_burn_token(),
    )
}

pub fn receive_cctp_mint_accounts_for(
    payer: &Pubkey,
    route: &Pubkey,
    mint: &Pubkey,
    nonce: &[u8; 32],
    fee_recipient_token_account: Pubkey,
    remote_domain: u32,
    remote_token: &[u8; 32],
) -> sra_cctp_adapter::accounts::ReceiveCctpMint {
    let (remote_token_messenger, token_pair) =
        cctp_remote_accounts_for(remote_domain, remote_token);
    sra_cctp_adapter::accounts::ReceiveCctpMint {
        payer: *payer,
        route: *route,
        route_caller: derive_cctp_route_caller(route),
        verified_fill: derive_cctp_verified_fill_pda(nonce).0,
        route_vault: derive_ata(route, mint),
        message_transmitter_program: CCTP_MESSAGE_TRANSMITTER_V2_ID,
        token_messenger_minter_program: CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
        transmitter_authority: Pubkey::find_program_address(
            &[
                b"message_transmitter_authority",
                CCTP_TOKEN_MESSENGER_MINTER_V2_ID.as_ref(),
            ],
            &CCTP_MESSAGE_TRANSMITTER_V2_ID,
        )
        .0,
        message_transmitter: derive_transmitter_state_pda(),
        used_nonce: derive_used_nonce_pda(nonce),
        transmitter_event_authority: event_authority(&CCTP_MESSAGE_TRANSMITTER_V2_ID),
        token_messenger: minter_pda(&[b"token_messenger"]).0,
        remote_token_messenger,
        token_minter: minter_pda(&[b"token_minter"]).0,
        local_token: minter_pda(&[b"local_token", mint.as_ref()]).0,
        token_pair,
        fee_recipient_token_account,
        custody_token_account: minter_pda(&[b"custody", mint.as_ref()]).0,
        minter_event_authority: event_authority(&CCTP_TOKEN_MESSENGER_MINTER_V2_ID),
        token_program: TOKEN_PROGRAM_ID,
        system_program: system_program::ID,
    }
}

pub fn receive_cctp_mint_ix(
    accounts: &sra_cctp_adapter::accounts::ReceiveCctpMint,
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Instruction {
    Instruction {
        program_id: CCTP_ADAPTER_PROGRAM_ID,
        accounts: accounts.to_account_metas(None),
        data: sra_cctp_adapter::instruction::ReceiveCctpMint {
            message,
            attestation,
        }
        .data(),
    }
}

/// Circle's own `receive_message`, as any third party would send it, minting
/// into `accounts.route_vault` with `caller` in the destination-caller slot.
pub fn circle_receive_message_ix(
    accounts: &sra_cctp_adapter::accounts::ReceiveCctpMint,
    caller: Pubkey,
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Instruction {
    let a = accounts;
    Instruction {
        program_id: CCTP_MESSAGE_TRANSMITTER_V2_ID,
        accounts: vec![
            AccountMeta::new(a.payer, true),
            AccountMeta::new_readonly(caller, true),
            AccountMeta::new_readonly(a.transmitter_authority, false),
            AccountMeta::new_readonly(a.message_transmitter, false),
            AccountMeta::new(a.used_nonce, false),
            AccountMeta::new_readonly(a.token_messenger_minter_program, false),
            AccountMeta::new_readonly(a.system_program, false),
            AccountMeta::new_readonly(a.transmitter_event_authority, false),
            AccountMeta::new_readonly(a.message_transmitter_program, false),
            AccountMeta::new_readonly(a.token_messenger, false),
            AccountMeta::new_readonly(a.remote_token_messenger, false),
            AccountMeta::new(a.token_minter, false),
            AccountMeta::new(a.local_token, false),
            AccountMeta::new_readonly(a.token_pair, false),
            AccountMeta::new(a.fee_recipient_token_account, false),
            AccountMeta::new(a.route_vault, false),
            AccountMeta::new(a.custody_token_account, false),
            AccountMeta::new_readonly(a.token_program, false),
            AccountMeta::new_readonly(a.minter_event_authority, false),
            AccountMeta::new_readonly(a.token_messenger_minter_program, false),
        ],
        data: encode_anchor_instruction_data("receive_message", &(message, attestation)),
    }
}

/// Wrap a MessageTransmitter instruction in the owner-signed
/// `receive_as_route_caller`. The route caller PDA cannot sign the outer
/// transaction, so its signer flag is dropped here and restored by the adapter.
pub fn receive_as_route_caller_ix(
    owner: &Pubkey,
    route: &Pubkey,
    transmitter_ix: &Instruction,
) -> Instruction {
    let route_caller = derive_cctp_route_caller(route);
    let mut accounts = sra_cctp_adapter::accounts::ReceiveAsRouteCaller {
        owner: *owner,
        route: *route,
        route_caller,
        message_transmitter_program: transmitter_ix.program_id,
    }
    .to_account_metas(None);
    accounts.extend(transmitter_ix.accounts.iter().cloned().map(|mut meta| {
        meta.is_signer &= meta.pubkey != route_caller;
        meta
    }));
    Instruction {
        program_id: CCTP_ADAPTER_PROGRAM_ID,
        accounts,
        data: sra_cctp_adapter::instruction::ReceiveAsRouteCaller {
            transmitter_ix_data: transmitter_ix.data.clone(),
        }
        .data(),
    }
}

/// Create the sample route with the CCTP adapter (instead of Across) as its
/// one allowed adapter; returns the PDA and its `route_config_hash`.
pub fn create_cctp_route_with_hash(
    svm: &mut LiteSVM,
    payer: &Keypair,
    owner: &Keypair,
    mint: Pubkey,
    salt: [u8; 32],
) -> (Pubkey, [u8; 32]) {
    let mut params = sample_create_route_params(mint, salt);
    params.allowed_adapters = vec![CCTP_ADAPTER_PROGRAM_ID];
    let hash = route_config_hash_for(&owner.pubkey(), &params);
    let (route_pda, _) = derive_route_pda(&owner.pubkey(), &hash, &params.salt);
    let ix = create_route_ix_with_hash(
        &payer.pubkey(),
        &owner.pubkey(),
        hash,
        params,
        &[CCTP_ADAPTER_PROGRAM_ID],
    );
    send_ix(svm, ix, payer, &[owner]).expect("create_route should succeed");
    (route_pda, hash)
}

pub fn fetch_cctp_verified_fill(
    svm: &LiteSVM,
    pda: &Pubkey,
) -> sra_cctp_adapter::state::VerifiedFill {
    let acct = svm.get_account(pda).expect("verified_fill account exists");
    sra_cctp_adapter::state::VerifiedFill::try_deserialize(&mut acct.data.as_slice())
        .expect("valid VerifiedFill")
}
