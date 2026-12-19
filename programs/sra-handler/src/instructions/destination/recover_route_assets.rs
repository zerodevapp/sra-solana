use anchor_lang::prelude::*;
use anchor_spl::associated_token::get_associated_token_address_with_program_id;
use anchor_spl::token_interface::{
    transfer_checked, Mint, TokenAccount, TokenInterface, TransferChecked,
};
use sra_common::{
    errors::SraError,
    seeds::{route_config_hash, SEED_EXECUTION, SEED_SRA_ROUTE},
    types::SolanaSraRoute,
};

use crate::events::{RouteSolRecovered, RouteTokenRecovered};

fn checked_route_hash(route: &SolanaSraRoute, route_key: Pubkey) -> Result<[u8; 32]> {
    let hash = route_config_hash(
        &route.owner,
        route.source_chain_id,
        &route.expected_mint,
        &route.action_config,
    )?;
    let (expected_route, bump) = Pubkey::find_program_address(
        &[
            SEED_SRA_ROUTE,
            route.owner.as_ref(),
            hash.as_ref(),
            route.salt.as_ref(),
        ],
        &crate::ID,
    );
    require_keys_eq!(route_key, expected_route, SraError::InvalidRecoveryAccount);
    require_eq!(route.bump, bump, SraError::InvalidRecoveryAccount);
    Ok(hash)
}

#[derive(Accounts)]
pub struct RecoverRouteToken<'info> {
    pub owner: Signer<'info>,
    #[account(has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    #[account(seeds = [SEED_EXECUTION, route.key().as_ref()], bump)]
    pub execution_authority: SystemAccount<'info>,
    #[account(owner = token_program.key())]
    pub mint: InterfaceAccount<'info, Mint>,
    #[account(mut, token::mint = mint, token::token_program = token_program)]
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

pub(crate) fn recover_token_handler(
    ctx: Context<RecoverRouteToken>,
    from_execution_authority: bool,
) -> Result<()> {
    let route = &ctx.accounts.route;
    let route_key = route.key();
    let authority = if from_execution_authority {
        ctx.accounts.execution_authority.key()
    } else {
        route_key
    };
    require_keys_eq!(
        ctx.accounts.source_token_account.owner,
        authority,
        SraError::InvalidRecoveryAccount
    );
    if from_execution_authority {
        let execution_vault = get_associated_token_address_with_program_id(
            &authority,
            &route.expected_mint,
            &ctx.accounts.token_program.key(),
        );
        require_keys_neq!(
            ctx.accounts.source_token_account.key(),
            execution_vault,
            SraError::ProtectedExecutionVault
        );
    }

    let amount = ctx.accounts.source_token_account.amount;
    require!(amount > 0, SraError::NothingToRecover);
    let route_config_hash = checked_route_hash(route, route_key)?;
    let route_bump = [route.bump];
    let execution_bump = [ctx.bumps.execution_authority];
    let seeds: &[&[u8]] = if from_execution_authority {
        &[SEED_EXECUTION, route_key.as_ref(), execution_bump.as_ref()]
    } else {
        &[
            SEED_SRA_ROUTE,
            route.owner.as_ref(),
            route_config_hash.as_ref(),
            route.salt.as_ref(),
            route_bump.as_ref(),
        ]
    };
    let signer_seeds: &[&[&[u8]]] = &[seeds];
    let signer = if from_execution_authority {
        ctx.accounts.execution_authority.to_account_info()
    } else {
        route.to_account_info()
    };
    transfer_checked(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.key(),
            TransferChecked {
                from: ctx.accounts.source_token_account.to_account_info(),
                mint: ctx.accounts.mint.to_account_info(),
                to: ctx.accounts.owner_token_account.to_account_info(),
                authority: signer,
            },
            signer_seeds,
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
        from_execution_authority,
    });
    Ok(())
}

#[derive(Accounts)]
pub struct RecoverRouteSol<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut, has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    #[account(mut, seeds = [SEED_EXECUTION, route.key().as_ref()], bump)]
    pub execution_authority: SystemAccount<'info>,
    pub system_program: Program<'info, System>,
}

pub(crate) fn recover_sol_handler(
    ctx: Context<RecoverRouteSol>,
    from_execution_authority: bool,
) -> Result<()> {
    let route_key = ctx.accounts.route.key();
    checked_route_hash(&ctx.accounts.route, route_key)?;
    let rent = Rent::get()?;
    let (source, minimum_balance) = if from_execution_authority {
        (ctx.accounts.execution_authority.to_account_info(), 0)
    } else {
        (
            ctx.accounts.route.to_account_info(),
            rent.minimum_balance(ctx.accounts.route.to_account_info().data_len()),
        )
    };
    let amount = source
        .lamports()
        .checked_sub(minimum_balance)
        .filter(|amount| *amount > 0)
        .ok_or(SraError::NothingToRecover)?;
    if from_execution_authority {
        let bump = [ctx.bumps.execution_authority];
        let seeds: &[&[u8]] = &[SEED_EXECUTION, route_key.as_ref(), bump.as_ref()];
        let signer_seeds: &[&[&[u8]]] = &[seeds];
        let cpi_accounts = anchor_lang::system_program::Transfer {
            from: source,
            to: ctx.accounts.owner.to_account_info(),
        };
        anchor_lang::system_program::transfer(
            CpiContext::new_with_signer(
                ctx.accounts.system_program.key(),
                cpi_accounts,
                signer_seeds,
            ),
            amount,
        )?;
    } else {
        let route_info = ctx.accounts.route.to_account_info();
        let owner_info = ctx.accounts.owner.to_account_info();
        **route_info.try_borrow_mut_lamports()? = route_info
            .lamports()
            .checked_sub(amount)
            .ok_or(SraError::ArithmeticOverflow)?;
        **owner_info.try_borrow_mut_lamports()? = owner_info
            .lamports()
            .checked_add(amount)
            .ok_or(SraError::ArithmeticOverflow)?;
    }

    emit!(RouteSolRecovered {
        route: route_key,
        owner: ctx.accounts.owner.key(),
        amount,
        from_execution_authority,
    });
    Ok(())
}
