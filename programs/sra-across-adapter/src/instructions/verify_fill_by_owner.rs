use anchor_lang::prelude::*;

use crate::events::AcrossFillVerifiedByOwner;
use crate::instructions::verify_fill::relay_and_route_bound_fill;
use crate::instructions::verify_fill_after_close::VerifyAcrossFillAfterClose;
use crate::utils::fill_status::deserialize_fill_status;
use crate::utils::svm_spoke::types::{FillStatus, RelayData};
use crate::AcrossAdapterError;

pub fn handler(
    ctx: Context<VerifyAcrossFillAfterClose>,
    relay_hash: [u8; 32],
    relay_data: RelayData,
) -> Result<()> {
    require_keys_eq!(
        *ctx.accounts.fill_status.owner,
        ctx.accounts.across_program.key(),
        AcrossAdapterError::InvalidFillStatus
    );
    let status = {
        let data = ctx.accounts.fill_status.try_borrow_data()?;
        deserialize_fill_status(&data)?
    };
    require!(
        matches!(status, FillStatus::Filled),
        AcrossAdapterError::FillNotCompleted
    );

    let verified = relay_and_route_bound_fill(
        &ctx.accounts.route,
        relay_hash,
        &relay_data,
        ctx.bumps.verified_fill,
    )?;
    ctx.accounts.verified_fill.set_inner(verified);

    emit!(AcrossFillVerifiedByOwner {
        verified_fill: ctx.accounts.verified_fill.key(),
        route: ctx.accounts.route.key(),
        owner: ctx.accounts.owner.key(),
        mint: relay_data.output_token,
        fill_id: relay_hash,
        amount: relay_data.output_amount,
        expected_amount: relay_data.output_amount,
        source_chain_id: relay_data.origin_chain_id,
    });

    Ok(())
}
