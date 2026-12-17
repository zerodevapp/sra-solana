//! Owner-gated destination fund recovery.
//!
//! Returns one fill's staged amount from the shared execution vault to the route
//! owner's canonical ATA and advances that receipt to the terminal `Recovered` state.

use anchor_lang::prelude::*;
use anchor_spl::token::{transfer_checked, Mint, Token, TokenAccount, TransferChecked};
use sra_common::{
    errors::SraError,
    seeds::SEED_EXECUTION,
    types::{ExecutionStatus, FillReceipt, SolanaSraRoute},
};

use crate::events::FundsRecovered;

#[derive(Accounts)]
pub struct RecoverFunds<'info> {
    /// Recovery authority (route owner).
    pub owner: Signer<'info>,
    #[account(has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    /// The fill lifecycle marker.
    #[account(mut, has_one = route)]
    pub fill_receipt: Box<Account<'info, FillReceipt>>,
    /// Decimals read live for transfer_checked.
    #[account(address = route.expected_mint)]
    pub expected_mint: Box<Account<'info, Mint>>,
    /// CHECK: execution-vault authority PDA; signs the transfer.
    #[account(seeds = [SEED_EXECUTION, route.key().as_ref()], bump)]
    pub execution_authority: UncheckedAccount<'info>,
    #[account(
        mut,
        associated_token::mint = expected_mint,
        associated_token::authority = execution_authority,
    )]
    pub execution_vault: Box<Account<'info, TokenAccount>>,
    /// Payout target: the owner's canonical ATA.
    #[account(
        mut,
        associated_token::mint = expected_mint,
        associated_token::authority = owner,
    )]
    pub owner_token_account: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
}

pub(crate) fn handler(ctx: Context<RecoverFunds>) -> Result<()> {
    // Recoverable from Finalized (actions not yet run, or a run aborted before
    // marking failure — e.g. CU exhaustion) or ActionsFailed; the rest are terminal.
    require!(
        matches!(
            ctx.accounts.fill_receipt.execution_status,
            ExecutionStatus::Finalized | ExecutionStatus::ActionsFailed
        ),
        SraError::InvalidExecutionStatus
    );

    // ActionsFailed is set during preflight, before any transfer; both eligible
    // states are owed the full finalized amount, not the shared vault balance.
    let amount = ctx.accounts.fill_receipt.amount;
    let vault_balance = ctx.accounts.execution_vault.amount;
    require!(amount > 0 && vault_balance > 0, SraError::NothingToRecover);
    require!(vault_balance >= amount, SraError::InsufficientVaultBalance);

    let route_key = ctx.accounts.route.key();
    let bump = [ctx.bumps.execution_authority];
    let seeds: &[&[u8]] = &[SEED_EXECUTION, route_key.as_ref(), bump.as_ref()];
    let signer_seeds: &[&[&[u8]]] = &[seeds];
    transfer_checked(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.key(),
            TransferChecked {
                from: ctx.accounts.execution_vault.to_account_info(),
                mint: ctx.accounts.expected_mint.to_account_info(),
                to: ctx.accounts.owner_token_account.to_account_info(),
                authority: ctx.accounts.execution_authority.to_account_info(),
            },
            signer_seeds,
        ),
        amount,
        ctx.accounts.expected_mint.decimals,
    )?;

    ctx.accounts.fill_receipt.execution_status = ExecutionStatus::Recovered;

    emit!(FundsRecovered {
        route: route_key,
        owner: ctx.accounts.owner.key(),
        fill_id: ctx.accounts.fill_receipt.fill_id,
        amount,
    });

    Ok(())
}
