//! Circle CCTP v2 TokenMessengerMinter mock for LiteSVM tests, installed at
//! the real program id. The source side runs the burn and records the sent
//! params. The destination side (`handle_receive_*_message`) follows
//! `circlefin/solana-cctp-contracts@ec16e95` check for check, with Circle's
//! account list, state layouts and error numbers; tests plant the state. The
//! one rule left out is the TokenMinter pause. The token accounts are marked
//! `dup` so that aliasing them is decided by Circle's constraints alone, not by
//! this Anchor version's duplicate-account check.

use anchor_lang::prelude::*;
use anchor_spl::token::{burn, transfer, Burn, Mint, Token, TokenAccount, Transfer};

declare_id!("CCTPV2vPZJS2u2BBsUoscuikbYjnpFmbFsvVuJdgUMQe");

pub const MESSAGE_TRANSMITTER_ID: Pubkey = pubkey!("CCTPV2Sm4AdWt5296sk4P66VBZ7bEhcARwFaaS9YPbeC");

const TOKEN_MESSENGER_MIN_FINALITY_THRESHOLD: u32 = 500;

/// Circle's `TokenMessengerError` numbers for the variants this mock raises.
#[error_code]
pub enum TokenMessengerError {
    #[msg("Invalid token messenger")]
    InvalidTokenMessenger = 2,
    #[msg("Malformed message")]
    MalformedMessage = 4,
    #[msg("Invalid message body version")]
    InvalidMessageBodyVersion = 5,
    #[msg("Invalid amount")]
    InvalidAmount = 6,
    #[msg("Invalid destination domain")]
    InvalidDestinationDomain = 7,
    #[msg("Invalid mint recipient")]
    InvalidMintRecipient = 9,
    #[msg("Invalid token pair")]
    InvalidTokenPair = 11,
    #[msg("Fee exceeds amount")]
    FeeExceedsAmount = 14,
    #[msg("Fee exceeds max fee")]
    FeeExceedsMaxFee = 15,
    #[msg("Message has expired")]
    MessageExpired = 16,
    #[msg("Unsupported finality threshold")]
    UnsupportedFinalityThreshold = 17,
    #[msg("Max fee must be less than amount")]
    MaxFeeMustBeLessThanAmount = 27,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct TokenMessenger {
    pub denylister: Pubkey,
    pub owner: Pubkey,
    pub pending_owner: Pubkey,
    pub message_body_version: u32,
    pub authority_bump: u8,
    pub fee_recipient: Pubkey,
    pub min_fee_controller: Pubkey,
    pub min_fee: u32,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct RemoteTokenMessenger {
    pub domain: u32,
    pub token_messenger: Pubkey,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct TokenMinter {
    pub token_controller: Pubkey,
    pub pauser: Pubkey,
    pub paused: bool,
    pub bump: u8,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct TokenPair {
    pub remote_domain: u32,
    pub remote_token: Pubkey,
    pub local_token: Pubkey,
    pub bump: u8,
}

#[account]
#[derive(Debug, InitSpace)]
pub struct LocalToken {
    pub custody: Pubkey,
    pub mint: Pubkey,
    pub burn_limit_per_message: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub amount_sent: u128,
    pub amount_received: u128,
    pub bump: u8,
    pub custody_bump: u8,
}

#[event]
pub struct MintAndWithdraw {
    pub mint_recipient: Pubkey,
    pub amount: u64,
    pub mint_token: Pubkey,
    pub fee_collected: u64,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct HandleReceiveMessageParams {
    pub remote_domain: u32,
    pub sender: Pubkey,
    pub finality_threshold_executed: u32,
    pub message_body: Vec<u8>,
    pub authority_bump: u8,
}

/// Circle's `BurnMessage` reader: 228-byte minimum, version checked against
/// TokenMessenger state, u64 fields in 32-byte slots whose top 24 bytes are zero.
pub struct BurnMessage<'a>(&'a [u8]);

impl<'a> BurnMessage<'a> {
    const BURN_TOKEN_INDEX: usize = 4;
    const MINT_RECIPIENT_INDEX: usize = 36;
    const AMOUNT_INDEX: usize = 68;
    const MAX_FEE_INDEX: usize = 132;
    const FEE_EXECUTED_INDEX: usize = 164;
    const EXPIRATION_BLOCK_INDEX: usize = 196;
    const HOOK_DATA_INDEX: usize = 228;

    pub fn new(expected_version: u32, body: &'a [u8]) -> Result<Self> {
        require_gte!(
            body.len(),
            Self::HOOK_DATA_INDEX,
            TokenMessengerError::MalformedMessage
        );
        require_eq!(
            expected_version,
            u32::from_be_bytes(body[..4].try_into().unwrap()),
            TokenMessengerError::InvalidMessageBodyVersion
        );
        Ok(Self(body))
    }

    fn bytes32(&self, at: usize) -> [u8; 32] {
        self.0[at..at + 32].try_into().unwrap()
    }

    fn u64_slot(&self, at: usize) -> Result<u64> {
        require!(
            self.0[at..at + 24].iter().all(|byte| *byte == 0),
            TokenMessengerError::MalformedMessage
        );
        Ok(u64::from_be_bytes(
            self.0[at + 24..at + 32].try_into().unwrap(),
        ))
    }

    pub fn burn_token_bytes(&self) -> Result<[u8; 32]> {
        Ok(self.bytes32(Self::BURN_TOKEN_INDEX))
    }
}

/// Independent mirror of the IDL's params type; `tests/mock_cctp.rs` pins the
/// two against each other, so don't merge them.
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug, PartialEq, Eq)]
pub struct DepositForBurnParams {
    pub amount: u64,
    pub destination_domain: u32,
    pub mint_recipient: Pubkey,
    pub destination_caller: Pubkey,
    pub max_fee: u64,
    pub min_finality_threshold: u32,
}

/// Records the sent params (Borsh) for tests to read; not the real wire message.
#[account]
#[derive(InitSpace)]
pub struct MessageSent {
    pub rent_payer: Pubkey,
    pub created_at: i64,
    #[max_len(128)]
    pub message: Vec<u8>,
}

#[program]
pub mod mock_cctp {
    use super::*;

    pub fn deposit_for_burn(
        ctx: Context<DepositForBurn>,
        params: DepositForBurnParams,
    ) -> Result<()> {
        require_gt!(params.amount, 0, TokenMessengerError::InvalidAmount);
        require_gt!(
            params.amount,
            params.max_fee,
            TokenMessengerError::MaxFeeMustBeLessThanAmount
        );
        // min-fee/denylist checks are left to the Surfpool E2E.

        burn(
            CpiContext::new(
                ctx.accounts.token_program.key(),
                Burn {
                    mint: ctx.accounts.burn_token_mint.to_account_info(),
                    from: ctx.accounts.burn_token_account.to_account_info(),
                    authority: ctx.accounts.owner.to_account_info(),
                },
            ),
            params.amount,
        )?;

        let message_sent = &mut ctx.accounts.message_sent_event_data;
        message_sent.rent_payer = ctx.accounts.event_rent_payer.key();
        message_sent.created_at = Clock::get()?.unix_timestamp;
        message_sent.message = borsh::to_vec(&params)?;
        Ok(())
    }

    pub fn handle_receive_finalized_message(
        ctx: Context<HandleReceiveMessage>,
        params: HandleReceiveMessageParams,
    ) -> Result<()> {
        handle_receive_message(ctx, &params)
    }

    pub fn handle_receive_unfinalized_message(
        ctx: Context<HandleReceiveMessage>,
        params: HandleReceiveMessageParams,
    ) -> Result<()> {
        require_gte!(
            params.finality_threshold_executed,
            TOKEN_MESSENGER_MIN_FINALITY_THRESHOLD,
            TokenMessengerError::UnsupportedFinalityThreshold
        );
        handle_receive_message(ctx, &params)
    }
}

fn handle_receive_message(
    ctx: Context<HandleReceiveMessage>,
    params: &HandleReceiveMessageParams,
) -> Result<()> {
    require_eq!(
        params.sender,
        ctx.accounts.remote_token_messenger.token_messenger,
        TokenMessengerError::InvalidTokenMessenger
    );
    let burn_message = BurnMessage::new(
        ctx.accounts.token_messenger.message_body_version,
        &params.message_body,
    )?;
    let mint_recipient =
        Pubkey::new_from_array(burn_message.bytes32(BurnMessage::MINT_RECIPIENT_INDEX));
    let amount = burn_message.u64_slot(BurnMessage::AMOUNT_INDEX)?;
    let fee_executed = burn_message.u64_slot(BurnMessage::FEE_EXECUTED_INDEX)?;
    let expiration_block = burn_message.u64_slot(BurnMessage::EXPIRATION_BLOCK_INDEX)?;
    let max_fee = burn_message.u64_slot(BurnMessage::MAX_FEE_INDEX)?;

    require!(
        expiration_block == 0 || expiration_block > Clock::get()?.slot,
        TokenMessengerError::MessageExpired
    );
    require!(fee_executed < amount, TokenMessengerError::FeeExceedsAmount);
    require!(
        fee_executed <= max_fee,
        TokenMessengerError::FeeExceedsMaxFee
    );
    require_keys_eq!(
        ctx.accounts.recipient_token_account.key(),
        mint_recipient,
        TokenMessengerError::InvalidMintRecipient
    );

    let amount_less_fees = amount - fee_executed;
    let local_token = &mut ctx.accounts.local_token;
    if fee_executed > 0 {
        local_token.amount_received = local_token
            .amount_received
            .saturating_add(fee_executed as u128);
        transfer_from_custody(
            &ctx.accounts.token_minter,
            &ctx.accounts.custody_token_account,
            &ctx.accounts.fee_recipient_token_account,
            &ctx.accounts.token_program,
            fee_executed,
        )?;
    }
    local_token.messages_received = local_token.messages_received.saturating_add(1);
    local_token.amount_received = local_token
        .amount_received
        .saturating_add(amount_less_fees as u128);
    transfer_from_custody(
        &ctx.accounts.token_minter,
        &ctx.accounts.custody_token_account,
        &ctx.accounts.recipient_token_account,
        &ctx.accounts.token_program,
        amount_less_fees,
    )?;

    emit_cpi!(MintAndWithdraw {
        mint_recipient,
        amount: amount_less_fees,
        mint_token: ctx.accounts.local_token.mint,
        fee_collected: fee_executed,
    });
    Ok(())
}

fn transfer_from_custody<'info>(
    token_minter: &Account<'info, TokenMinter>,
    custody: &Account<'info, TokenAccount>,
    to: &Account<'info, TokenAccount>,
    token_program: &Program<'info, Token>,
    amount: u64,
) -> Result<()> {
    transfer(
        CpiContext::new(
            token_program.key(),
            Transfer {
                from: custody.to_account_info(),
                to: to.to_account_info(),
                authority: token_minter.to_account_info(),
            },
        )
        .with_signer(&[&[b"token_minter", &[token_minter.bump]]]),
        amount,
    )
}

#[event_cpi]
#[derive(Accounts)]
#[instruction(params: HandleReceiveMessageParams)]
pub struct HandleReceiveMessage<'info> {
    #[account(
        seeds = [b"message_transmitter_authority", crate::ID.as_ref()],
        bump = params.authority_bump,
        seeds::program = MESSAGE_TRANSMITTER_ID,
    )]
    pub authority_pda: Signer<'info>,
    pub token_messenger: Box<Account<'info, TokenMessenger>>,
    #[account(
        constraint = params.remote_domain == remote_token_messenger.domain
            @ TokenMessengerError::InvalidDestinationDomain,
    )]
    pub remote_token_messenger: Box<Account<'info, RemoteTokenMessenger>>,
    pub token_minter: Box<Account<'info, TokenMinter>>,
    #[account(
        mut,
        seeds = [b"local_token", local_token.mint.as_ref()],
        bump = local_token.bump,
    )]
    pub local_token: Box<Account<'info, LocalToken>>,
    #[account(
        constraint = token_pair.local_token == local_token.key()
            @ TokenMessengerError::InvalidTokenPair,
        seeds = [
            b"token_pair",
            params.remote_domain.to_string().as_bytes(),
            &BurnMessage::new(token_messenger.message_body_version, &params.message_body)?
                .burn_token_bytes()?,
        ],
        bump = token_pair.bump,
    )]
    pub token_pair: Box<Account<'info, TokenPair>>,
    #[account(
        mut,
        dup,
        associated_token::authority = token_messenger.fee_recipient,
        associated_token::mint = local_token.mint,
    )]
    pub fee_recipient_token_account: Box<Account<'info, TokenAccount>>,
    #[account(mut, dup, constraint = recipient_token_account.mint == local_token.mint)]
    pub recipient_token_account: Box<Account<'info, TokenAccount>>,
    #[account(
        mut,
        dup,
        constraint = custody_token_account.mint == local_token.mint,
        seeds = [b"custody", local_token.mint.as_ref()],
        bump = local_token.custody_bump,
    )]
    pub custody_token_account: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
}

/// Account order mirrors the deployed `DepositForBurnContext`; the trailing
/// `event_cpi` pair rides in `remaining_accounts`.
#[derive(Accounts)]
pub struct DepositForBurn<'info> {
    pub owner: Signer<'info>,
    #[account(mut)]
    pub event_rent_payer: Signer<'info>,
    /// CHECK: unused parity placeholder.
    pub sender_authority_pda: UncheckedAccount<'info>,
    #[account(mut)]
    pub burn_token_account: Box<Account<'info, TokenAccount>>,
    /// CHECK: unused parity placeholder.
    pub denylist_account: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    #[account(mut)]
    pub message_transmitter: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    pub token_messenger: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    pub remote_token_messenger: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    pub token_minter: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    #[account(mut)]
    pub local_token: UncheckedAccount<'info>,
    #[account(mut)]
    pub burn_token_mint: Box<Account<'info, Mint>>,
    #[account(init, payer = event_rent_payer, space = 8 + MessageSent::INIT_SPACE)]
    pub message_sent_event_data: Box<Account<'info, MessageSent>>,
    /// CHECK: unused parity placeholder.
    pub message_transmitter_program: UncheckedAccount<'info>,
    /// CHECK: unused parity placeholder.
    pub token_messenger_minter_program: UncheckedAccount<'info>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}
