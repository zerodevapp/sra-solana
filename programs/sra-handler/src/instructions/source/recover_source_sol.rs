use anchor_lang::prelude::*;
use sra_common::{errors::SraError, types::SraConfig};

use crate::events::SourceSolRecovered;

#[derive(Accounts)]
pub struct RecoverSourceSol<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut, has_one = owner)]
    pub sra_config: Box<Account<'info, SraConfig>>,
}

pub(crate) fn handler(ctx: Context<RecoverSourceSol>) -> Result<()> {
    let config_info = ctx.accounts.sra_config.to_account_info();
    let owner_info = ctx.accounts.owner.to_account_info();
    let rent_minimum = Rent::get()?.minimum_balance(config_info.data_len());
    let amount = config_info
        .lamports()
        .checked_sub(rent_minimum)
        .filter(|amount| *amount > 0)
        .ok_or(SraError::NothingToRecover)?;

    **config_info.try_borrow_mut_lamports()? = config_info
        .lamports()
        .checked_sub(amount)
        .ok_or(SraError::ArithmeticOverflow)?;
    **owner_info.try_borrow_mut_lamports()? = owner_info
        .lamports()
        .checked_add(amount)
        .ok_or(SraError::ArithmeticOverflow)?;

    emit!(SourceSolRecovered {
        sra_config: ctx.accounts.sra_config.key(),
        owner: ctx.accounts.owner.key(),
        amount,
    });
    Ok(())
}
