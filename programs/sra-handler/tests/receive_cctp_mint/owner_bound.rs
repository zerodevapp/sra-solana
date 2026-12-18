use super::*;
use common::custody::recover_unverified_fill_ix;

#[test]
fn owner_bound_burn_requires_owner_and_records_atomically() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let message = dest.bound_message();
    let bytes = message.encode();

    dest.assert_rejected(
        &mut svm,
        dest.third_party_receive_ix(bytes.clone(), dest.sign(&bytes)),
        &[],
        custom(CIRCLE_INVALID_DESTINATION_CALLER),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    let mut accounts = dest.accounts();
    accounts.caller = dest.owner.pubkey();
    send_ix(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &dest.payer,
        &[&dest.owner],
    )
    .expect("owner receives and records in one instruction");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
    assert!(dest.snapshot(&svm).fill_recorded);
    dest.finalize(&mut svm).expect("recorded fill finalizes");
}

#[test]
fn owner_can_receive_and_recover_a_bound_burn_the_adapter_rejects() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    plant_cctp_remote(&mut svm, &dest.mint, ETHEREUM_CCTP_DOMAIN);
    let mut message = dest.bound_message();
    message.source_domain = ETHEREUM_CCTP_DOMAIN;
    let bytes = message.encode();
    let mut accounts = dest.accounts();
    accounts.caller = dest.owner.pubkey();
    (accounts.remote_token_messenger, accounts.token_pair) =
        cctp_remote_accounts(ETHEREUM_CCTP_DOMAIN);

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[&dest.owner],
        adapter_error(CctpAdapterError::SourceDomainMismatch),
        CCTP_ADAPTER_PROGRAM_ID,
    );
    send_ix(
        &mut svm,
        circle_receive_message_ix(
            &accounts,
            dest.owner.pubkey(),
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &dest.payer,
        &[&dest.owner],
    )
    .expect("owner receives directly through Circle");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
    assert!(!dest.snapshot(&svm).fill_recorded);

    dest.assert_rejected(
        &mut svm,
        verify_cctp_mint_ix(
            &dest.owner.pubkey(),
            &dest.route,
            NONCE,
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &[&dest.owner],
        adapter_error(CctpAdapterError::SourceDomainMismatch),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let owner_ata = create_ata(&mut svm, &dest.payer, &dest.owner.pubkey(), &dest.mint);
    send_ix(
        &mut svm,
        recover_unverified_fill_ix(
            &dest.payer.pubkey(),
            &dest.owner.pubkey(),
            &dest.route,
            NONCE,
            AMOUNT,
            &dest.mint,
            &dest.route_vault,
            &owner_ata,
        ),
        &dest.payer,
        &[&dest.owner],
    )
    .expect("owner recovers the unsupported mint");
    assert_eq!(fetch_token_balance(&svm, &owner_ata), AMOUNT);
    assert_eq!(fetch_token_balance(&svm, &dest.route_vault), 0);
    assert_eq!(
        status(&svm, &derive_fill_receipt_pda(&dest.route, &NONCE).0),
        ExecutionStatus::Recovered
    );
}
