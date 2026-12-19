//! Verifying Circle CCTP v2 MessageTransmitter mock for LiteSVM destination
//! tests, installed at the real program id. `receive_message` follows
//! `circlefin/solana-cctp-contracts@ec16e95` check for check and in the same
//! order, with Circle's account list, state layouts and error numbers, so a
//! caller meets the same attestation, destination-caller and used-nonce rules
//! it would meet on mainnet. Tests plant the state; there is no admin surface.

use anchor_lang::prelude::*;
use solana_program::{
    instruction::{AccountMeta, Instruction},
    keccak,
    program::invoke_signed,
    secp256k1_recover::secp256k1_recover,
};

declare_id!("CCTPV2Sm4AdWt5296sk4P66VBZ7bEhcARwFaaS9YPbeC");

const SOURCE_DOMAIN_INDEX: usize = 4;
const DESTINATION_DOMAIN_INDEX: usize = 8;
const NONCE_INDEX: usize = 12;
const SENDER_INDEX: usize = 44;
const RECIPIENT_INDEX: usize = 76;
const DESTINATION_CALLER_INDEX: usize = 108;
const FINALITY_THRESHOLD_EXECUTED_INDEX: usize = 144;
const MESSAGE_BODY_INDEX: usize = 148;

const FINALITY_THRESHOLD_FINALIZED: u32 = 2000;
const ATTESTATION_SIGNATURE_LENGTH: usize = 65;

/// `⌊n/2⌋` for the secp256k1 order, big-endian: the smallest `s` libsecp256k1
/// 0.6 (Circle's pin) reports as high.
const SECP256K1_HALF_N: [u8; 32] = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0,
];

/// Circle's `MessageTransmitterError` numbers for the variants this mock raises.
#[error_code]
pub enum MessageTransmitterError {
    #[msg("Instruction is not allowed at this time")]
    ProgramPaused = 1,
    #[msg("Invalid destination caller")]
    InvalidDestinationCaller = 14,
    #[msg("Invalid destination domain")]
    InvalidDestinationDomain = 18,
    #[msg("Invalid message version")]
    InvalidMessageVersion = 19,
    #[msg("Invalid recipient program")]
    InvalidRecipientProgram = 21,
    #[msg("Malformed message")]
    MalformedMessage = 25,
    #[msg("Invalid signature order or dupe")]
    InvalidSignatureOrderOrDupe = 26,
    #[msg("Invalid attester signature")]
    InvalidAttesterSignature = 27,
    #[msg("Invalid attestation length")]
    InvalidAttestationLength = 28,
    #[msg("Invalid signature recovery ID")]
    InvalidSignatureRecoveryId = 29,
    #[msg("Invalid signature S value")]
    InvalidSignatureSValue = 30,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct MessageTransmitter {
    pub owner: Pubkey,
    pub pending_owner: Pubkey,
    pub attester_manager: Pubkey,
    pub pauser: Pubkey,
    pub paused: bool,
    pub local_domain: u32,
    pub version: u32,
    pub signature_threshold: u32,
    #[max_len(1)]
    pub enabled_attesters: Vec<Pubkey>,
    pub max_message_body_size: u64,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct UsedNonce {
    pub is_used: bool,
}

#[event]
pub struct MessageReceived {
    pub caller: Pubkey,
    pub source_domain: u32,
    pub nonce: [u8; 32],
    pub sender: Pubkey,
    pub finality_threshold_executed: u32,
    pub message_body: Vec<u8>,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct ReceiveMessageParams {
    pub message: Vec<u8>,
    pub attestation: Vec<u8>,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct HandleReceiveMessageParams {
    pub remote_domain: u32,
    pub sender: Pubkey,
    pub finality_threshold_executed: u32,
    pub message_body: Vec<u8>,
    pub authority_bump: u8,
}

fn u32_be(message: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(message[at..at + 4].try_into().unwrap())
}

fn pubkey_at(message: &[u8], at: usize) -> Pubkey {
    Pubkey::new_from_array(message[at..at + 32].try_into().unwrap())
}

fn recover_attester(message_hash: &keccak::Hash, signature: &[u8]) -> Result<Pubkey> {
    let recovery_id = signature[ATTESTATION_SIGNATURE_LENGTH - 1];
    require!(
        (27..=30).contains(&recovery_id),
        MessageTransmitterError::InvalidSignatureRecoveryId
    );
    require!(
        signature[32..64] < SECP256K1_HALF_N[..],
        MessageTransmitterError::InvalidSignatureSValue
    );
    let pubkey = secp256k1_recover(message_hash.as_ref(), recovery_id - 27, &signature[..64])
        .map_err(|_| error!(MessageTransmitterError::InvalidAttesterSignature))?;
    let mut address = keccak::hash(&pubkey.to_bytes()).to_bytes();
    address[..12].fill(0);
    Ok(Pubkey::new_from_array(address))
}

impl MessageTransmitter {
    fn verify_attestation_signatures(
        &self,
        message_hash: &keccak::Hash,
        attestation: &[u8],
    ) -> Result<()> {
        require_eq!(
            attestation.len(),
            ATTESTATION_SIGNATURE_LENGTH * self.signature_threshold as usize,
            MessageTransmitterError::InvalidAttestationLength
        );
        let mut last_attester = Pubkey::default();
        for signature in attestation.chunks_exact(ATTESTATION_SIGNATURE_LENGTH) {
            let attester = recover_attester(message_hash, signature)?;
            require!(
                attester > last_attester,
                MessageTransmitterError::InvalidSignatureOrderOrDupe
            );
            require!(
                self.enabled_attesters.contains(&attester),
                MessageTransmitterError::InvalidAttesterSignature
            );
            last_attester = attester;
        }
        Ok(())
    }
}

#[program]
pub mod mock_cctp_transmitter {
    use super::*;

    pub fn receive_message<'info>(
        ctx: Context<'info, ReceiveMessage<'info>>,
        params: ReceiveMessageParams,
    ) -> Result<()> {
        let state = &ctx.accounts.message_transmitter;
        require!(!state.paused, MessageTransmitterError::ProgramPaused);

        let message = params.message.as_slice();
        require_gte!(
            message.len(),
            MESSAGE_BODY_INDEX,
            MessageTransmitterError::MalformedMessage
        );
        require_eq!(
            state.version,
            u32_be(message, 0),
            MessageTransmitterError::InvalidMessageVersion
        );
        state.verify_attestation_signatures(&keccak::hash(message), &params.attestation)?;
        require!(
            u32_be(message, DESTINATION_DOMAIN_INDEX) == state.local_domain,
            MessageTransmitterError::InvalidDestinationDomain
        );
        let destination_caller = pubkey_at(message, DESTINATION_CALLER_INDEX);
        if destination_caller != Pubkey::default() {
            require_keys_eq!(
                destination_caller,
                ctx.accounts.caller.key(),
                MessageTransmitterError::InvalidDestinationCaller
            );
        }

        let source_domain = u32_be(message, SOURCE_DOMAIN_INDEX);
        let sender = pubkey_at(message, SENDER_INDEX);
        let nonce: [u8; 32] = message[NONCE_INDEX..SENDER_INDEX].try_into().unwrap();
        ctx.accounts.used_nonce.is_used = true;

        let receiver_key = ctx.accounts.receiver.key();
        require_keys_eq!(
            pubkey_at(message, RECIPIENT_INDEX),
            receiver_key,
            MessageTransmitterError::InvalidRecipientProgram
        );

        let authority_bump = ctx.bumps.authority_pda;
        let mut accounts = vec![AccountMeta::new_readonly(
            ctx.accounts.authority_pda.key(),
            true,
        )];
        accounts.extend(ctx.remaining_accounts.iter().map(|account| AccountMeta {
            pubkey: account.key(),
            is_signer: account.is_signer,
            is_writable: account.is_writable,
        }));

        let finality_threshold_executed = u32_be(message, FINALITY_THRESHOLD_EXECUTED_INDEX);
        let message_body = message[MESSAGE_BODY_INDEX..].to_vec();
        let handler_name = if finality_threshold_executed < FINALITY_THRESHOLD_FINALIZED {
            "global:handle_receive_unfinalized_message"
        } else {
            "global:handle_receive_finalized_message"
        };
        let mut data = solana_program::hash::hash(handler_name.as_bytes()).to_bytes()[..8].to_vec();
        HandleReceiveMessageParams {
            remote_domain: source_domain,
            sender,
            finality_threshold_executed,
            message_body: message_body.clone(),
            authority_bump,
        }
        .serialize(&mut data)?;

        let mut account_infos = vec![ctx.accounts.authority_pda.to_account_info()];
        account_infos.extend(ctx.remaining_accounts.iter().cloned());
        invoke_signed(
            &Instruction {
                program_id: receiver_key,
                accounts,
                data,
            },
            &account_infos,
            &[&[
                b"message_transmitter_authority",
                receiver_key.as_ref(),
                &[authority_bump],
            ]],
        )?;

        emit_cpi!(MessageReceived {
            caller: ctx.accounts.caller.key(),
            source_domain,
            nonce,
            sender,
            finality_threshold_executed,
            message_body,
        });
        Ok(())
    }
}

#[event_cpi]
#[derive(Accounts)]
#[instruction(params: ReceiveMessageParams)]
pub struct ReceiveMessage<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub caller: Signer<'info>,
    /// CHECK: signer-only PDA the receiver authenticates this program by.
    #[account(
        seeds = [b"message_transmitter_authority", receiver.key().as_ref()],
        bump,
    )]
    pub authority_pda: UncheckedAccount<'info>,
    pub message_transmitter: Box<Account<'info, MessageTransmitter>>,
    #[account(
        init,
        payer = payer,
        space = 8 + UsedNonce::INIT_SPACE,
        seeds = [b"used_nonce", &params.message[NONCE_INDEX..SENDER_INDEX]],
        bump,
    )]
    pub used_nonce: Box<Account<'info, UsedNonce>>,
    /// CHECK: the program the message names as recipient.
    #[account(
        constraint = receiver.executable,
        constraint = receiver.key() != crate::ID,
    )]
    pub receiver: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}
