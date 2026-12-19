use anchor_lang::prelude::*;
use anchor_spl::token::{transfer_checked, Mint, Token, TokenAccount, TransferChecked};
use sra_common::{
    errors::SraError,
    seeds::{route_config_hash, SEED_FILL_RECEIPT, SEED_SRA_ROUTE},
    types::{ExecutionStatus, FillReceipt, SolanaSraRoute},
};

use crate::events::UnverifiedFillRecovered;

#[derive(Accounts)]
#[instruction(fill_id: [u8; 32])]
pub struct RecoverUnverifiedFill<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub owner: Signer<'info>,
    #[account(has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    #[account(
        init,
        payer = payer,
        space = 8 + FillReceipt::INIT_SPACE,
        seeds = [SEED_FILL_RECEIPT, route.key().as_ref(), &fill_id],
        bump,
    )]
    pub fill_receipt: Box<Account<'info, FillReceipt>>,
    #[account(address = route.expected_mint)]
    pub expected_mint: Box<Account<'info, Mint>>,
    #[account(
        mut,
        token::mint = expected_mint,
        token::authority = route,
    )]
    pub route_token_account: Box<Account<'info, TokenAccount>>,
    #[account(
        mut,
        token::mint = expected_mint,
        token::authority = owner,
    )]
    pub owner_token_account: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

pub(crate) fn handler(
    ctx: Context<RecoverUnverifiedFill>,
    fill_id: [u8; 32],
    amount: u64,
) -> Result<()> {
    require!(amount > 0, SraError::NothingToRecover);
    require!(
        ctx.accounts.route_token_account.amount >= amount,
        SraError::InsufficientVaultBalance
    );

    let route = &ctx.accounts.route;
    let route_key = route.key();
    let config_hash = route_config_hash(
        &route.owner,
        route.source_chain_id,
        &route.expected_mint,
        &route.action_config,
    )?;
    let bump = [route.bump];
    let seeds: &[&[u8]] = &[
        SEED_SRA_ROUTE,
        route.owner.as_ref(),
        config_hash.as_ref(),
        route.salt.as_ref(),
        bump.as_ref(),
    ];
    transfer_checked(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.key(),
            TransferChecked {
                from: ctx.accounts.route_token_account.to_account_info(),
                mint: ctx.accounts.expected_mint.to_account_info(),
                to: ctx.accounts.owner_token_account.to_account_info(),
                authority: route.to_account_info(),
            },
            &[seeds],
        ),
        amount,
        ctx.accounts.expected_mint.decimals,
    )?;

    ctx.accounts.fill_receipt.set_inner(FillReceipt {
        route: route_key,
        fill_id,
        amount,
        expected_amount: amount,
        execution_status: ExecutionStatus::Recovered,
        finalized_at: Clock::get()?.unix_timestamp,
        bump: ctx.bumps.fill_receipt,
    });

    emit!(UnverifiedFillRecovered {
        route: route_key,
        owner: ctx.accounts.owner.key(),
        fill_id,
        amount,
    });

    Ok(())
}
