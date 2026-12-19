use anchor_lang::prelude::*;
use anchor_spl::token_interface::{
    transfer_checked, Mint, TokenAccount, TokenInterface, TransferChecked,
};
use sra_common::{
    errors::SraError,
    seeds::{route_config_hash, SEED_SRA_ROUTE},
    types::SolanaSraRoute,
};

use crate::events::{RouteSolRecovered, RouteTokenRecovered};

#[derive(Accounts)]
pub struct RecoverRouteToken<'info> {
    pub owner: Signer<'info>,
    #[account(has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    #[account(owner = token_program.key())]
    pub mint: InterfaceAccount<'info, Mint>,
    #[account(
        mut,
        token::mint = mint,
        token::authority = route,
        token::token_program = token_program,
    )]
    pub source_token_account: InterfaceAccount<'info, TokenAccount>,
    #[account(
        mut,
        associated_token::mint = mint,
        associated_token::authority = owner,
        associated_token::token_program = token_program,
    )]
    pub owner_token_account: InterfaceAccount<'info, TokenAccount>,
    pub token_program: Interface<'info, TokenInterface>,
}

pub(crate) fn recover_token_handler(ctx: Context<RecoverRouteToken>) -> Result<()> {
    let route = &ctx.accounts.route;
    let route_key = route.key();
    require_keys_neq!(
        ctx.accounts.mint.key(),
        route.expected_mint,
        SraError::ProtectedExpectedMint
    );

    let amount = ctx.accounts.source_token_account.amount;
    require!(amount > 0, SraError::NothingToRecover);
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
                from: ctx.accounts.source_token_account.to_account_info(),
                mint: ctx.accounts.mint.to_account_info(),
                to: ctx.accounts.owner_token_account.to_account_info(),
                authority: route.to_account_info(),
            },
            &[seeds],
        ),
        amount,
        ctx.accounts.mint.decimals,
    )?;

    emit!(RouteTokenRecovered {
        route: route_key,
        owner: ctx.accounts.owner.key(),
        source_token_account: ctx.accounts.source_token_account.key(),
        mint: ctx.accounts.mint.key(),
        amount,
    });
    Ok(())
}

#[derive(Accounts)]
pub struct RecoverRouteSol<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut, has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
}

pub(crate) fn recover_sol_handler(ctx: Context<RecoverRouteSol>) -> Result<()> {
    let route_info = ctx.accounts.route.to_account_info();
    let owner_info = ctx.accounts.owner.to_account_info();
    let rent_minimum = Rent::get()?.minimum_balance(route_info.data_len());
    let amount = route_info
        .lamports()
        .checked_sub(rent_minimum)
        .filter(|amount| *amount > 0)
        .ok_or(SraError::NothingToRecover)?;
    **route_info.try_borrow_mut_lamports()? = route_info
        .lamports()
        .checked_sub(amount)
        .ok_or(SraError::ArithmeticOverflow)?;
    **owner_info.try_borrow_mut_lamports()? = owner_info
        .lamports()
        .checked_add(amount)
        .ok_or(SraError::ArithmeticOverflow)?;

    emit!(RouteSolRecovered {
        route: ctx.accounts.route.key(),
        owner: ctx.accounts.owner.key(),
        amount,
    });
    Ok(())
}
