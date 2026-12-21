use super::*;
use anchor_spl::token_2022::spl_token_2022::{
    extension::{BaseStateWithExtensions, ExtensionType, StateWithExtensions},
    instruction::initialize_account3,
    state::{Account as TokenAccountState, Mint as MintState},
};

pub fn create_token_account(
    svm: &mut LiteSVM,
    payer: &Keypair,
    token_program: &Pubkey,
    mint: &Pubkey,
    authority: &Pubkey,
) -> Pubkey {
    let mint_data = svm.get_account(mint).expect("mint exists").data;
    let mint_extensions = StateWithExtensions::<MintState>::unpack(&mint_data)
        .expect("initialized mint")
        .get_extension_types()
        .expect("mint extension types");
    let space = ExtensionType::try_calculate_account_len::<TokenAccountState>(
        &ExtensionType::get_required_init_account_extensions(&mint_extensions),
    )
    .expect("token account length");
    let account = Keypair::new();
    let instructions = [
        solana_system_interface::instruction::create_account(
            &payer.pubkey(),
            &account.pubkey(),
            svm.minimum_balance_for_rent_exemption(space),
            space as u64,
            token_program,
        ),
        initialize_account3(token_program, &account.pubkey(), mint, authority)
            .expect("initialize_account3"),
    ];
    send_instructions(svm, &instructions, payer, &[&account]).expect("create token account");
    account.pubkey()
}

pub fn set_legacy_token_owner(
    svm: &mut LiteSVM,
    payer: &Keypair,
    current_owner: &Keypair,
    token_account: &Pubkey,
    new_owner: &Pubkey,
) {
    let instruction = anchor_spl::token::spl_token::instruction::set_authority(
        &TOKEN_PROGRAM_ID,
        token_account,
        Some(new_owner),
        anchor_spl::token::spl_token::instruction::AuthorityType::AccountOwner,
        &current_owner.pubkey(),
        &[],
    )
    .expect("set token-account owner instruction");
    send_ix(svm, instruction, payer, &[current_owner]).expect("set token-account owner");
}

pub type TxResult = Result<(), Box<litesvm::types::FailedTransactionMetadata>>;

pub fn accounts_snapshot(
    svm: &LiteSVM,
    addresses: &[Pubkey],
) -> Vec<Option<solana_account::Account>> {
    addresses
        .iter()
        .map(|address| svm.get_account(address))
        .collect()
}

pub fn recover_unverified_fill_ix(
    payer: &Pubkey,
    owner: &Pubkey,
    route: &Pubkey,
    fill_id: [u8; 32],
    amount: u64,
    mint: &Pubkey,
    route_token_account: &Pubkey,
    owner_token_account: &Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: sra_handler::accounts::RecoverUnverifiedFill {
            payer: *payer,
            owner: *owner,
            route: *route,
            fill_receipt: derive_fill_receipt_pda(route, &fill_id).0,
            expected_mint: *mint,
            route_token_account: *route_token_account,
            owner_token_account: *owner_token_account,
            token_program: TOKEN_PROGRAM_ID,
            system_program: system_program::ID,
        }
        .to_account_metas(None),
        data: sra_handler::instruction::RecoverUnverifiedFill { fill_id, amount }.data(),
    }
}
