mod common;

use anchor_lang::{error::ErrorCode, InstructionData, ToAccountMetas};
use anchor_spl::token::ID as TOKEN_PROGRAM_ID;
use common::*;
use litesvm::LiteSVM;
use solana_instruction::Instruction;
use solana_keypair::Keypair;
use solana_pubkey::Pubkey;
use solana_signer::Signer;
use solana_system_interface::instruction::transfer;
use sra_common::errors::SraError;

fn route_token_ix(
    owner: Pubkey,
    route: Pubkey,
    mint: Pubkey,
    source: Pubkey,
    destination: Pubkey,
    token_program: Pubkey,
) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: sra_handler::accounts::RecoverRouteToken {
            owner,
            route,
            mint,
            source_token_account: source,
            owner_token_account: destination,
            token_program,
        }
        .to_account_metas(None),
        data: sra_handler::instruction::RecoverRouteToken {}.data(),
    }
}

fn route_sol_ix(owner: Pubkey, route: Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: sra_handler::accounts::RecoverRouteSol { owner, route }.to_account_metas(None),
        data: sra_handler::instruction::RecoverRouteSol {}.data(),
    }
}

fn recover_route_token(
    svm: &mut LiteSVM,
    payer: &Keypair,
    owner: &Keypair,
    route: Pubkey,
    mint: Pubkey,
    token_program: Pubkey,
    noncanonical_destination: bool,
) {
    let create_account = if token_program == TOKEN_2022_PROGRAM_ID {
        create_ata_2022
    } else {
        create_ata
    };
    let source = create_account(svm, payer, &route, &mint);
    let destination = if noncanonical_destination {
        common::custody::create_token_account(svm, payer, &token_program, &mint, &owner.pubkey())
    } else {
        create_account(svm, payer, &owner.pubkey(), &mint)
    };
    if token_program == TOKEN_2022_PROGRAM_ID {
        mint_to_2022(svm, payer, payer, &mint, &source, 400_000);
    } else {
        mint_to(svm, payer, payer, &mint, &source, 400_000);
    }
    let ix = route_token_ix(
        owner.pubkey(),
        route,
        mint,
        source,
        destination,
        token_program,
    );
    let metadata =
        send_ix_with_meta(svm, ix.clone(), payer, &[owner]).expect("route token recovery");
    let event = extract_anchor_event::<sra_handler::events::RouteTokenRecovered>(&metadata.logs)
        .expect("RouteTokenRecovered event");
    assert_eq!(event.route, route);
    assert_eq!(event.owner, owner.pubkey());
    assert_eq!(event.source_token_account, source);
    assert_eq!(event.mint, mint);
    assert_eq!(event.amount, 400_000);
    assert_eq!(fetch_token_balance(svm, &source), 0);
    assert_eq!(fetch_token_balance(svm, &destination), 400_000);
    let error = send_ix(svm, ix, payer, &[owner])
        .expect_err("repeated token recovery must reject")
        .err
        .clone();
    assert_sra_error(error, 0, SraError::NothingToRecover);
    assert_eq!(fetch_token_balance(svm, &destination), 400_000);
}

#[test]
fn route_owner_recovers_unrelated_legacy_and_token_2022_mints() {
    let mut svm = setup_svm();
    let payer = funded_keypair(&mut svm, 20 * SOL);
    let owner = funded_keypair(&mut svm, SOL);
    let route_mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let route = create_sample_route(&mut svm, &payer, &owner, route_mint, [3; 32]);
    let legacy_mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let token_2022_mint = create_mint_2022(&mut svm, &payer, &payer.pubkey(), 6);

    recover_route_token(
        &mut svm,
        &payer,
        &owner,
        route,
        legacy_mint,
        TOKEN_PROGRAM_ID,
        true,
    );
    recover_route_token(
        &mut svm,
        &payer,
        &owner,
        route,
        token_2022_mint,
        TOKEN_2022_PROGRAM_ID,
        false,
    );
    assert_eq!(fetch_route(&svm, &route).owner, owner.pubkey());
}

#[test]
fn route_recovery_protects_expected_mint_and_foreign_accounts() {
    let mut svm = setup_svm();
    let payer = funded_keypair(&mut svm, 10 * SOL);
    let owner = funded_keypair(&mut svm, SOL);
    let mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let route = create_sample_route(&mut svm, &payer, &owner, mint, [4; 32]);
    let owner_ata = create_ata(&mut svm, &payer, &owner.pubkey(), &mint);
    let payer_ata = create_ata(&mut svm, &payer, &payer.pubkey(), &mint);
    mint_to(&mut svm, &payer, &payer, &mint, &payer_ata, 300_000);

    let foreign = route_token_ix(
        owner.pubkey(),
        route,
        mint,
        payer_ata,
        owner_ata,
        TOKEN_PROGRAM_ID,
    );
    let error = send_ix(&mut svm, foreign, &payer, &[&owner])
        .expect_err("foreign token account must reject")
        .err
        .clone();
    assert_eq!(error, anchor_error(ErrorCode::ConstraintTokenOwner));
    assert_eq!(fetch_token_balance(&svm, &payer_ata), 300_000);
    assert_eq!(fetch_token_balance(&svm, &owner_ata), 0);

    let route_vault = derive_ata(&route, &mint);
    mint_to(&mut svm, &payer, &payer, &mint, &route_vault, 200_000);
    let wrong_destination = route_token_ix(
        owner.pubkey(),
        route,
        mint,
        route_vault,
        payer_ata,
        TOKEN_PROGRAM_ID,
    );
    let error = send_ix(&mut svm, wrong_destination, &payer, &[&owner])
        .expect_err("route recovery cannot pay another owner's token account")
        .err
        .clone();
    assert_eq!(error, anchor_error(ErrorCode::ConstraintTokenOwner));
    assert_eq!(fetch_token_balance(&svm, &route_vault), 200_000);
    assert_eq!(fetch_token_balance(&svm, &payer_ata), 300_000);
    let error = send_ix(
        &mut svm,
        route_token_ix(
            owner.pubkey(),
            route,
            mint,
            route_vault,
            owner_ata,
            TOKEN_PROGRAM_ID,
        ),
        &payer,
        &[&owner],
    )
    .expect_err("expected mint must use fill-scoped recovery")
    .err
    .clone();
    assert_sra_error(error, 0, SraError::ProtectedExpectedMint);
    assert_eq!(fetch_token_balance(&svm, &route_vault), 200_000);
    assert_eq!(fetch_token_balance(&svm, &owner_ata), 0);

    let fill_id = [7; 32];
    send_ix(
        &mut svm,
        common::custody::recover_unverified_fill_ix(
            &payer.pubkey(),
            &owner.pubkey(),
            &route,
            fill_id,
            200_000,
            &mint,
            &route_vault,
            &owner_ata,
        ),
        &payer,
        &[&owner],
    )
    .expect("expected mint recovery must retire the fill ID");
    assert_eq!(fetch_token_balance(&svm, &route_vault), 0);
    assert_eq!(fetch_token_balance(&svm, &owner_ata), 200_000);
    assert_eq!(
        status(&svm, &derive_fill_receipt_pda(&route, &fill_id).0),
        sra_common::types::ExecutionStatus::Recovered
    );
}

#[test]
fn route_sol_recovery_preserves_rent_and_owner_authority() {
    let mut svm = setup_svm();
    let payer = funded_keypair(&mut svm, 10 * SOL);
    let owner = funded_keypair(&mut svm, SOL);
    let mint = create_mint(&mut svm, &payer, &payer.pubkey(), 6);
    let route = create_sample_route(&mut svm, &payer, &owner, mint, [5; 32]);
    let route_before = svm.get_account(&route).unwrap();
    send_ix(
        &mut svm,
        transfer(&payer.pubkey(), &route, 700_000),
        &payer,
        &[],
    )
    .unwrap();
    let owner_before = svm.get_account(&owner.pubkey()).unwrap().lamports;
    let metadata = send_ix_with_meta(
        &mut svm,
        route_sol_ix(owner.pubkey(), route),
        &payer,
        &[&owner],
    )
    .unwrap();
    let event = extract_anchor_event::<sra_handler::events::RouteSolRecovered>(&metadata.logs)
        .expect("RouteSolRecovered event");
    assert_eq!(event.route, route);
    assert_eq!(event.owner, owner.pubkey());
    assert_eq!(event.amount, 700_000);
    assert_eq!(svm.get_account(&route).unwrap(), route_before);
    assert_eq!(
        svm.get_account(&owner.pubkey()).unwrap().lamports,
        owner_before + 700_000,
    );
    let error = send_ix(
        &mut svm,
        route_sol_ix(owner.pubkey(), route),
        &payer,
        &[&owner],
    )
    .expect_err("repeated route SOL recovery must reject")
    .err
    .clone();
    assert_sra_error(error, 0, SraError::NothingToRecover);

    let attacker = funded_keypair(&mut svm, SOL);
    let error = send_ix(
        &mut svm,
        route_sol_ix(attacker.pubkey(), route),
        &payer,
        &[&attacker],
    )
    .expect_err("non-owner SOL recovery must reject")
    .err
    .clone();
    assert_eq!(error, anchor_error(ErrorCode::ConstraintHasOne));
    assert_eq!(svm.get_account(&route).unwrap(), route_before);
}
