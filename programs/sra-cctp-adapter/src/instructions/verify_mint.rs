//! Legacy verification for burns received separately, regardless of their caller.
//! It still requires a currently valid Circle attestation. The nonce receipt
//! proves consumption of the nonce, not the historical message bytes or amount;
//! neither it nor a vault balance can replace a missing attestation after rotation.
//! New inbound burns use `receive_cctp_mint` to capture evidence during receipt.

use anchor_lang::prelude::*;
use anchor_spl::associated_token::get_associated_token_address;
use solana_program::keccak;
use sra_common::{
    constants::{
        chain_id_for_cctp_domain, CCTP_MESSAGE_TRANSMITTER_V2_ID, CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
    },
    seeds::SEED_VERIFIED_FILL,
    types::SolanaSraRoute,
};

use crate::events::CctpMintVerified;
use crate::state::VerifiedFill;
use crate::utils::attestation::verify_attestation_signatures;
use crate::utils::cctp_state::{deserialize_message_transmitter, deserialize_used_nonce};
use crate::utils::message::{BurnMessage, CctpMessage, BURN_MESSAGE_BODY_VERSION};
use crate::CctpAdapterError;

#[derive(Accounts)]
#[instruction(nonce: [u8; 32])]
pub struct VerifyCctpMint<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    /// CHECK: MessageTransmitter v2 state, pinned by seeds + owner; read as
    /// raw bytes (never CPI'd), so its layout is validated by
    /// `deserialize_message_transmitter` in the handler body.
    #[account(
        seeds = [b"message_transmitter"],
        bump,
        seeds::program = CCTP_MESSAGE_TRANSMITTER_V2_ID,
        owner = CCTP_MESSAGE_TRANSMITTER_V2_ID,
    )]
    pub message_transmitter: UncheckedAccount<'info>,
    /// CHECK: per-nonce receipt PDA created by `receive_message`, pinned by
    /// seeds + owner; proves nonce consumption. Parsed exact-layout in-body.
    #[account(
        seeds = [b"used_nonce", nonce.as_ref()],
        bump,
        seeds::program = CCTP_MESSAGE_TRANSMITTER_V2_ID,
        owner = CCTP_MESSAGE_TRANSMITTER_V2_ID,
    )]
    pub used_nonce: UncheckedAccount<'info>,
    /// The committed destination route the mint is being verified against. An
    /// `Account` here requires it to be a genuine handler-owned route.
    pub route: Box<Account<'info, SolanaSraRoute>>,
    #[account(
        init,
        payer = payer,
        space = 8 + VerifiedFill::INIT_SPACE,
        seeds = [SEED_VERIFIED_FILL, crate::ID.as_ref(), nonce.as_ref()],
        bump,
    )]
    pub verified_fill: Box<Account<'info, VerifiedFill>>,
    pub system_program: Program<'info, System>,
}

pub fn handler(
    ctx: Context<VerifyCctpMint>,
    nonce: [u8; 32],
    message: Vec<u8>,
    attestation: Vec<u8>,
) -> Result<()> {
    // 1. Live transmitter config (the deserializer enforces its validity).
    let state = {
        let data = ctx.accounts.message_transmitter.try_borrow_data()?;
        deserialize_message_transmitter(&data)?
    };

    // 2. Attestation binds the caller-supplied bytes to Circle's trust root.
    verify_attestation_signatures(
        &keccak::hash(&message),
        &attestation,
        state.signature_threshold,
        &state.enabled_attesters,
    )?;

    // 3. Check receipt in addition to the signature (attested ≠ received).
    let used_nonce = {
        let data = ctx.accounts.used_nonce.try_borrow_data()?;
        deserialize_used_nonce(&data)?
    };
    require!(used_nonce.is_used, CctpAdapterError::NonceNotUsed);

    // The atomic path delegates these two checks to the pinned transmitter.
    let msg = CctpMessage::parse(&message)?;
    require!(
        msg.version() == state.version,
        CctpAdapterError::MalformedMessage
    );
    require!(
        msg.destination_domain() == state.local_domain,
        CctpAdapterError::DestinationDomainMismatch
    );
    let fill = validated_fill(&ctx.accounts.route, nonce, &msg, ctx.bumps.verified_fill)?;
    record_fill(&mut ctx.accounts.verified_fill, fill);
    Ok(())
}

/// Check the same route, nonce and fee commitments on both paths. Each caller
/// must separately authenticate the bytes and establish that the receive happened.
pub(super) fn validated_fill(
    route: &Account<SolanaSraRoute>,
    nonce: [u8; 32],
    msg: &CctpMessage,
    bump: u8,
) -> Result<VerifiedFill> {
    require!(msg.nonce() == nonce, CctpAdapterError::NonceMismatch);
    require_keys_eq!(
        msg.recipient(),
        CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
        CctpAdapterError::InvalidRecipientProgram
    );

    let body = BurnMessage::parse(msg.body())?;
    require!(
        body.version() == BURN_MESSAGE_BODY_VERSION,
        CctpAdapterError::MalformedMessage
    );
    require_keys_eq!(
        body.mint_recipient(),
        get_associated_token_address(&route.key(), &route.expected_mint),
        CctpAdapterError::MintRecipientMismatch
    );
    require!(
        chain_id_for_cctp_domain(msg.source_domain()) == Some(route.source_chain_id),
        CctpAdapterError::SourceDomainMismatch
    );
    let amount = body.amount()?;
    let max_fee = body.max_fee()?;
    let fee_executed = body.fee_executed()?;
    require!(
        fee_executed <= max_fee && max_fee < amount,
        CctpAdapterError::FeeExceedsMaxFee
    );

    Ok(VerifiedFill {
        adapter: crate::ID,
        route: route.key(),
        fill_id: nonce,
        mint: route.expected_mint,
        amount: amount - fee_executed,
        expected_amount: amount - max_fee,
        source_chain_id: route.source_chain_id,
        created_at: Clock::get()?.unix_timestamp,
        bump,
    })
}

pub(super) fn record_fill(account: &mut Account<VerifiedFill>, fill: VerifiedFill) {
    account.set_inner(fill);
    emit!(CctpMintVerified {
        verified_fill: account.key(),
        route: account.route,
        mint: account.mint,
        fill_id: account.fill_id,
        amount: account.amount,
        expected_amount: account.expected_amount,
        source_chain_id: account.source_chain_id,
    });
}
