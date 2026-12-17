use super::*;

#[test]
fn owner_receives_a_bound_burn_the_atomic_path_rejects() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    plant_cctp_remote(&mut svm, &dest.mint, ETHEREUM_CCTP_DOMAIN);
    let mut message = dest.bound_message();
    message.source_domain = ETHEREUM_CCTP_DOMAIN;
    let bytes = message.encode();
    let mut accounts = dest.accounts();
    (accounts.remote_token_messenger, accounts.token_pair) =
        cctp_remote_accounts(ETHEREUM_CCTP_DOMAIN);

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        adapter_error(CctpAdapterError::SourceDomainMismatch),
        CCTP_ADAPTER_PROGRAM_ID,
    );
    dest.assert_rejected(
        &mut svm,
        circle_receive_message_ix(
            &accounts,
            dest.payer.pubkey(),
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &[],
        custom(CIRCLE_INVALID_DESTINATION_CALLER),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    let route_caller = derive_cctp_route_caller(&dest.route);
    let transmitter_ix =
        circle_receive_message_ix(&accounts, route_caller, bytes.clone(), dest.sign(&bytes));
    let meta = send_ix_with_meta(
        &mut svm,
        receive_as_route_caller_ix(&dest.owner.pubkey(), &dest.route, &transmitter_ix),
        &dest.payer,
        &[&dest.owner],
    )
    .expect("the route owner receives as the route caller");

    assert_eq!(
        dest.snapshot(&svm),
        Snapshot {
            route_vault: AMOUNT,
            custody: CUSTODY - AMOUNT,
            fee_recipient: 0,
            nonce_used: true,
            fill_recorded: false,
        }
    );
    let event: ReceivedAsRouteCaller =
        extract_anchor_event(&meta.logs).expect("ReceivedAsRouteCaller");
    assert_eq!(event.route, dest.route);
    assert_eq!(event.owner, dest.owner.pubkey());
    assert_eq!(event.route_caller, route_caller);
    assert_eq!(
        svm.get_account(&route_caller).map_or(0, |a| a.lamports),
        0,
        "the caller PDA only signs"
    );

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
}

#[test]
fn owner_receive_on_a_paused_route_is_then_verified() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    dest.pause_route(&mut svm);
    let message = dest.bound_message();
    let bytes = message.encode();

    send_ix(
        &mut svm,
        receive_as_route_caller_ix(
            &dest.owner.pubkey(),
            &dest.route,
            &dest.route_caller_receive_ix(&message),
        ),
        &dest.payer,
        &[&dest.owner],
    )
    .expect("the route owner receives as the route caller");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);

    dest.verify(&mut svm, bytes.clone(), dest.sign(&bytes))
        .expect("the received mint verifies");
    let vf = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(vf.route, dest.route);
    assert_eq!(vf.amount, AMOUNT);
}

#[test]
fn receive_as_route_caller_requires_the_route_owner() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let stranger = funded_keypair(&mut svm, SOL);
    let transmitter_ix = dest.route_caller_receive_ix(&dest.bound_message());

    dest.assert_rejected(
        &mut svm,
        receive_as_route_caller_ix(&stranger.pubkey(), &dest.route, &transmitter_ix),
        &[&stranger],
        anchor_error(ErrorCode::ConstraintHasOne),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let mut unsigned =
        receive_as_route_caller_ix(&dest.owner.pubkey(), &dest.route, &transmitter_ix);
    unsigned.accounts[0].is_signer = false;
    dest.assert_rejected(
        &mut svm,
        unsigned,
        &[],
        anchor_error(ErrorCode::AccountNotSigner),
        CCTP_ADAPTER_PROGRAM_ID,
    );
}

#[test]
fn receive_as_route_caller_signs_only_as_its_own_routes_caller() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let other_owner = funded_keypair(&mut svm, SOL);
    let (other_route, _) =
        create_cctp_route_with_hash(&mut svm, &dest.payer, &other_owner, dest.mint, [0x2B; 32]);
    let other_caller = derive_cctp_route_caller(&other_route);
    let message = dest.bound_message();
    let transmitter_ix = dest.route_caller_receive_ix(&message);

    let mut swapped_caller =
        receive_as_route_caller_ix(&dest.owner.pubkey(), &dest.route, &transmitter_ix);
    swapped_caller.accounts[2].pubkey = other_caller;
    dest.assert_rejected(
        &mut svm,
        swapped_caller,
        &[&dest.owner],
        anchor_error(ErrorCode::ConstraintSeeds),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let mut unsigned_caller = transmitter_ix.clone();
    unsigned_caller.accounts[1].is_signer = false;
    dest.assert_rejected(
        &mut svm,
        receive_as_route_caller_ix(&other_owner.pubkey(), &other_route, &unsigned_caller),
        &[&other_owner],
        anchor_error(ErrorCode::AccountNotSigner),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    let bytes = message.encode();
    let as_other_caller = circle_receive_message_ix(
        &dest.accounts(),
        other_caller,
        bytes.clone(),
        dest.sign(&bytes),
    );
    dest.assert_rejected(
        &mut svm,
        receive_as_route_caller_ix(&other_owner.pubkey(), &other_route, &as_other_caller),
        &[&other_owner],
        custom(CIRCLE_INVALID_DESTINATION_CALLER),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );
}

#[test]
fn receive_as_route_caller_calls_only_the_message_transmitter() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let transmitter_ix = dest.route_caller_receive_ix(&dest.bound_message());

    for program in [CCTP_TOKEN_MESSENGER_MINTER_V2_ID, mock_swap::ID] {
        let mut redirected = transmitter_ix.clone();
        redirected.program_id = program;
        dest.assert_rejected(
            &mut svm,
            receive_as_route_caller_ix(&dest.owner.pubkey(), &dest.route, &redirected),
            &[&dest.owner],
            anchor_error(ErrorCode::ConstraintAddress),
            CCTP_ADAPTER_PROGRAM_ID,
        );
    }
}

#[test]
fn receive_as_route_caller_adds_no_signature_but_the_route_callers() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bystander = funded_keypair(&mut svm, SOL);
    let message = dest.bound_message();
    let bytes = message.encode();
    let mut accounts = dest.accounts();
    accounts.payer = bystander.pubkey();
    let mut transmitter_ix = circle_receive_message_ix(
        &accounts,
        derive_cctp_route_caller(&dest.route),
        bytes.clone(),
        dest.sign(&bytes),
    );
    transmitter_ix.accounts[0].is_signer = false;

    let bystander_before = svm.get_account(&bystander.pubkey()).unwrap().lamports;
    dest.assert_rejected(
        &mut svm,
        receive_as_route_caller_ix(&dest.owner.pubkey(), &dest.route, &transmitter_ix),
        &[&dest.owner],
        anchor_error(ErrorCode::AccountNotSigner),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );
    assert_eq!(
        svm.get_account(&bystander.pubkey()).unwrap().lamports,
        bystander_before
    );
}
