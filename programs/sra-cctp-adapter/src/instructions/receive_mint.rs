use anchor_lang::prelude::*;
use anchor_spl::{
    associated_token::get_associated_token_address,
    token::{Token, TokenAccount},
};
use solana_program::{
    instruction::{AccountMeta, Instruction},
    program::invoke_signed,
};
use sra_common::{
    constants::{
        chain_id_for_cctp_domain, CCTP_MESSAGE_TRANSMITTER_V2_ID, CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
    },
    instruction_data::encode_anchor_instruction_data,
    seeds::{SEED_CCTP_ROUTE_CALLER, SEED_VERIFIED_FILL},
    types::SolanaSraRoute,
};

use super::verify_mint::record_verified_fill;
use crate::state::VerifiedFill;
use crate::utils::message::CctpMessage;
use crate::CctpAdapterError;

fn message_nonce(message: &[u8]) -> Result<[u8; 32]> {
    Ok(CctpMessage::parse(message)?.nonce())
}

#[derive(Accounts)]
#[instruction(message: Vec<u8>)]
pub struct ReceiveCctpMint<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub route: Box<Account<'info, SolanaSraRoute>>,
    /// CHECK: signer-only PDA presented to Circle as the destination caller.
    #[account(seeds = [SEED_CCTP_ROUTE_CALLER, route.key().as_ref()], bump)]
    pub route_caller: UncheckedAccount<'info>,
    #[account(
        init,
        payer = payer,
        space = 8 + VerifiedFill::INIT_SPACE,
        seeds = [SEED_VERIFIED_FILL, crate::ID.as_ref(), &message_nonce(&message)?],
        bump,
    )]
    pub verified_fill: Box<Account<'info, VerifiedFill>>,
    #[account(
        mut,
        address = get_associated_token_address(&route.key(), &route.expected_mint)
            @ CctpAdapterError::MintRecipientMismatch,
    )]
    pub route_vault: Box<Account<'info, TokenAccount>>,
    /// CHECK: pinned by address.
    #[account(address = CCTP_MESSAGE_TRANSMITTER_V2_ID)]
    pub message_transmitter_program: UncheckedAccount<'info>,
    /// CHECK: pinned by address; the only receiver this instruction calls.
    #[account(
        address = CCTP_TOKEN_MESSENGER_MINTER_V2_ID @ CctpAdapterError::InvalidRecipientProgram
    )]
    pub token_messenger_minter_program: UncheckedAccount<'info>,
    /// CHECK: validated by the MessageTransmitter.
    pub transmitter_authority: UncheckedAccount<'info>,
    /// CHECK: validated by the MessageTransmitter.
    pub message_transmitter: UncheckedAccount<'info>,
    /// CHECK: created by the MessageTransmitter.
    #[account(mut)]
    pub used_nonce: UncheckedAccount<'info>,
    /// CHECK: validated by the MessageTransmitter.
    pub transmitter_event_authority: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    pub token_messenger: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    pub remote_token_messenger: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    #[account(mut)]
    pub token_minter: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    #[account(mut)]
    pub local_token: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    pub token_pair: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    #[account(mut)]
    pub fee_recipient_token_account: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    #[account(mut)]
    pub custody_token_account: UncheckedAccount<'info>,
    /// CHECK: validated by the TokenMessengerMinter.
    pub minter_event_authority: UncheckedAccount<'info>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

pub fn handler(
    ctx: Context<ReceiveCctpMint>,
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Result<()> {
    let header = CctpMessage::parse(&message)?;
    let nonce = header.nonce();
    let route_key = ctx.accounts.route.key();
    let expected_mint = ctx.accounts.route.expected_mint;
    let source_chain_id = ctx.accounts.route.source_chain_id;
    require!(
        chain_id_for_cctp_domain(header.source_domain()) == Some(source_chain_id),
        CctpAdapterError::SourceDomainMismatch
    );

    // Order and flags are Circle's `receive_message` accounts at
    // circlefin/solana-cctp-contracts@ec16e95 as its client passes them: the
    // transmitter's own accounts and event pair, then the minter handler's.
    let a = &ctx.accounts;
    let (accounts, infos): (Vec<AccountMeta>, Vec<AccountInfo>) = [
        (a.payer.to_account_info(), true, true),
        (a.route_caller.to_account_info(), true, false),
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
        (a.token_minter.to_account_info(), false, true),
        (a.local_token.to_account_info(), false, true),
        (a.token_pair.to_account_info(), false, false),
        (a.fee_recipient_token_account.to_account_info(), false, true),
        (a.route_vault.to_account_info(), false, true),
        (a.custody_token_account.to_account_info(), false, true),
        (a.token_program.to_account_info(), false, false),
        (a.minter_event_authority.to_account_info(), false, false),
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

    let vault_before = ctx.accounts.route_vault.amount;
    invoke_signed(
        &Instruction {
            program_id: CCTP_MESSAGE_TRANSMITTER_V2_ID,
            accounts,
            data: encode_anchor_instruction_data("receive_message", &(message, attestation)),
        },
        &infos,
        &[&[
            SEED_CCTP_ROUTE_CALLER,
            route_key.as_ref(),
            &[ctx.bumps.route_caller],
        ]],
    )?;
    ctx.accounts.route_vault.reload()?;
    let minted = ctx
        .accounts
        .route_vault
        .amount
        .checked_sub(vault_before)
        .filter(|minted| *minted > 0)
        .ok_or(error!(CctpAdapterError::NothingMinted))?;

    record_verified_fill(
        &mut ctx.accounts.verified_fill,
        VerifiedFill {
            adapter: crate::ID,
            route: route_key,
            fill_id: nonce,
            mint: expected_mint,
            amount: minted,
            expected_amount: minted,
            source_chain_id,
            created_at: Clock::get()?.unix_timestamp,
            bump: ctx.bumps.verified_fill,
        },
    );
    Ok(())
}
