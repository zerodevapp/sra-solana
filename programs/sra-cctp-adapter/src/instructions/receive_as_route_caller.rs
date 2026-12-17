use anchor_lang::prelude::*;
use solana_program::{
    instruction::{AccountMeta, Instruction},
    program::invoke_signed,
};
use sra_common::{
    constants::CCTP_MESSAGE_TRANSMITTER_V2_ID, seeds::SEED_CCTP_ROUTE_CALLER, types::SolanaSraRoute,
};

use crate::events::ReceivedAsRouteCaller;

#[derive(Accounts)]
pub struct ReceiveAsRouteCaller<'info> {
    pub owner: Signer<'info>,
    #[account(has_one = owner)]
    pub route: Box<Account<'info, SolanaSraRoute>>,
    /// CHECK: signer-only PDA presented to Circle as the destination caller.
    #[account(seeds = [SEED_CCTP_ROUTE_CALLER, route.key().as_ref()], bump)]
    pub route_caller: UncheckedAccount<'info>,
    /// CHECK: pinned by address.
    #[account(address = CCTP_MESSAGE_TRANSMITTER_V2_ID)]
    pub message_transmitter_program: UncheckedAccount<'info>,
}

/// Circle hands every forwarded account, with its signer flag, to the program
/// the message names as recipient. That is safe only while the route owner is
/// the sole caller and the route caller PDA controls nothing.
pub fn handler<'info>(
    ctx: Context<'info, ReceiveAsRouteCaller<'info>>,
    transmitter_ix_data: Vec<u8>,
) -> Result<()> {
    let route = ctx.accounts.route.key();
    let route_caller = ctx.accounts.route_caller.key();
    let accounts = ctx
        .remaining_accounts
        .iter()
        .map(|account| AccountMeta {
            pubkey: *account.key,
            is_signer: account.is_signer || *account.key == route_caller,
            is_writable: account.is_writable,
        })
        .collect();
    invoke_signed(
        &Instruction {
            program_id: CCTP_MESSAGE_TRANSMITTER_V2_ID,
            accounts,
            data: transmitter_ix_data,
        },
        ctx.remaining_accounts,
        &[&[
            SEED_CCTP_ROUTE_CALLER,
            route.as_ref(),
            &[ctx.bumps.route_caller],
        ]],
    )?;

    emit!(ReceivedAsRouteCaller {
        route,
        owner: ctx.accounts.owner.key(),
        route_caller,
    });
    Ok(())
}
