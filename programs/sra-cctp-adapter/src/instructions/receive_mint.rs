//! Atomically receive a CCTP burn and record the evidence used by `finalize_fill`.
//! Anyone may pay. Only this adapter can sign for the route's destination caller,
//! and it does so only for Circle's `receive_message` on these exact bytes.

use anchor_lang::prelude::*;
use anchor_spl::token::{Token, TokenAccount};
use solana_program::{instruction::Instruction, program::invoke_signed};
use sra_common::{
    constants::{CCTP_MESSAGE_TRANSMITTER_V2_ID, CCTP_TOKEN_MESSENGER_MINTER_V2_ID},
    instruction_data::encode_anchor_instruction_data,
    seeds::SEED_VERIFIED_FILL,
    types::SolanaSraRoute,
};

use super::verify_mint::{record_fill, validated_fill};
use crate::{state::VerifiedFill, utils::message::CctpMessage};

pub const DESTINATION_CALLER_SEED: &[u8] = b"destination_caller";

#[derive(Accounts)]
#[instruction(nonce: [u8; 32])]
pub struct ReceiveCctpMint<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub route: Box<Account<'info, SolanaSraRoute>>,
    /// CHECK: empty signer PDA, distinct from any token custody authority.
    #[account(seeds = [DESTINATION_CALLER_SEED, route.key().as_ref()], bump)]
    pub destination_caller: UncheckedAccount<'info>,
    #[account(
        init, payer = payer, space = 8 + VerifiedFill::INIT_SPACE,
        seeds = [SEED_VERIFIED_FILL, crate::ID.as_ref(), nonce.as_ref()], bump,
    )]
    pub verified_fill: Box<Account<'info, VerifiedFill>>,
    #[account(mut, associated_token::authority = route, associated_token::mint = route.expected_mint)]
    pub route_vault: Box<Account<'info, TokenAccount>>,
    /// CHECK: only the deployed Circle transmitter can authenticate the mint.
    #[account(address = CCTP_MESSAGE_TRANSMITTER_V2_ID, executable)]
    pub message_transmitter_program: UncheckedAccount<'info>,
    /// CHECK: the only permitted receiver (also checked against the message).
    #[account(address = CCTP_TOKEN_MESSENGER_MINTER_V2_ID, executable)]
    pub token_messenger_minter_program: UncheckedAccount<'info>,
    /// CHECK: canonical Circle trust root; typed/owner-checked by the transmitter.
    #[account(seeds = [b"message_transmitter"], bump, seeds::program = CCTP_MESSAGE_TRANSMITTER_V2_ID)]
    pub message_transmitter: UncheckedAccount<'info>,
    /// CHECK: Circle initializes its per-nonce PDA from the exact message bytes.
    #[account(mut)]
    pub used_nonce: UncheckedAccount<'info>,
    /// CHECK: Circle pins its receiver authority PDA.
    pub transmitter_authority: UncheckedAccount<'info>,
    /// CHECK: Circle pins its event authority PDA.
    pub transmitter_event_authority: UncheckedAccount<'info>,
    /// CHECK: validated by the pinned TokenMessengerMinter.
    pub token_messenger: UncheckedAccount<'info>,
    /// CHECK: validated by the pinned TokenMessengerMinter against the source domain.
    pub remote_token_messenger: UncheckedAccount<'info>,
    /// CHECK: validated by the pinned TokenMessengerMinter.
    pub token_minter: UncheckedAccount<'info>,
    /// CHECK: validated by the pinned TokenMessengerMinter.
    #[account(mut)]
    pub local_token: UncheckedAccount<'info>,
    /// CHECK: validated by the pinned TokenMessengerMinter against the burn token.
    pub token_pair: UncheckedAccount<'info>,
    /// CHECK: Circle pins its fee recipient ATA.
    #[account(mut)]
    pub fee_recipient_token_account: UncheckedAccount<'info>,
    /// CHECK: Circle pins its custody token account.
    #[account(mut)]
    pub custody_token_account: UncheckedAccount<'info>,
    /// CHECK: Circle pins its receiver event authority PDA.
    pub receiver_event_authority: UncheckedAccount<'info>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

pub fn handler(
    ctx: Context<ReceiveCctpMint>,
    nonce: [u8; 32],
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Result<()> {
    let a = ctx.accounts;
    let msg = CctpMessage::parse(&message)?;
    // A pending zero-caller burn can also take this path, but only a PDA-bound
    // burn is guaranteed not to have been received separately first.
    if msg.destination_caller() != Pubkey::default() {
        require_keys_eq!(msg.destination_caller(), a.destination_caller.key());
    }
    let fill = validated_fill(&a.route, nonce, &msg, ctx.bumps.verified_fill)?;
    let before = a.route_vault.amount;

    // Circle @ ec16e95: ReceiveMessageContext, including its event CPI pair,
    // followed by HandleReceiveMessageContext (minus its transmitter signer).
    // Fixed slots and privileges: no relay-supplied instruction or remaining metas.
    let (accounts, infos): (Vec<_>, Vec<_>) = [
        (a.payer.to_account_info(), true, true),
        (a.destination_caller.to_account_info(), true, false),
        (a.transmitter_authority.to_account_info(), false, false),
        (a.message_transmitter.to_account_info(), false, false),
        (a.used_nonce.to_account_info(), false, true),
        (
            a.token_messenger_minter_program.to_account_info(),
            false,
            false,
        ),
        (a.system_program.to_account_info(), false, false),
        (
            a.transmitter_event_authority.to_account_info(),
            false,
            false,
        ),
        (
            a.message_transmitter_program.to_account_info(),
            false,
            false,
        ),
        (a.token_messenger.to_account_info(), false, false),
        (a.remote_token_messenger.to_account_info(), false, false),
        (a.token_minter.to_account_info(), false, false),
        (a.local_token.to_account_info(), false, true),
        (a.token_pair.to_account_info(), false, false),
        (a.fee_recipient_token_account.to_account_info(), false, true),
        (a.route_vault.to_account_info(), false, true),
        (a.custody_token_account.to_account_info(), false, true),
        (a.token_program.to_account_info(), false, false),
        (a.receiver_event_authority.to_account_info(), false, false),
        (
            a.token_messenger_minter_program.to_account_info(),
            false,
            false,
        ),
    ]
    .into_iter()
    .map(|(info, is_signer, is_writable)| {
        (
            AccountMeta {
                pubkey: *info.key,
                is_signer,
                is_writable,
            },
            info,
        )
    })
    .unzip();
    let route_key = a.route.key();
    invoke_signed(
        &Instruction {
            program_id: CCTP_MESSAGE_TRANSMITTER_V2_ID,
            accounts,
            data: encode_anchor_instruction_data("receive_message", &(message, attestation)),
        },
        &infos,
        &[&[
            DESTINATION_CALLER_SEED,
            route_key.as_ref(),
            &[ctx.bumps.destination_caller],
        ]],
    )?;

    // Pin the actual net credit as well as the attested amount. Old vault dust,
    // a successful no-op, or the boolean nonce receipt alone cannot create a fill.
    a.route_vault.reload()?;
    require_eq!(
        u128::from(a.route_vault.amount),
        u128::from(before) + u128::from(fill.amount)
    );
    record_fill(&mut a.verified_fill, fill);
    Ok(())
}
