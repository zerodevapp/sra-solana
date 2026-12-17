use super::*;

#[test]
fn receive_cctp_mint_mints_and_records_in_one_instruction() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);

    let meta = dest
        .receive(&mut svm, &dest.message())
        .expect("receive_cctp_mint should succeed");

    assert_eq!(
        dest.snapshot(&svm),
        Snapshot {
            route_vault: AMOUNT,
            custody: CUSTODY - AMOUNT,
            fee_recipient: 0,
            nonce_used: true,
            fill_recorded: true,
        }
    );
    let (verified_fill, bump) = derive_cctp_verified_fill_pda(&NONCE);
    let vf = fetch_cctp_verified_fill(&svm, &verified_fill);
    assert_eq!(vf.adapter, CCTP_ADAPTER_PROGRAM_ID);
    assert_eq!(vf.route, dest.route);
    assert_eq!(vf.fill_id, NONCE);
    assert_eq!(vf.mint, dest.mint);
    assert_eq!(vf.amount, AMOUNT);
    assert_eq!(vf.expected_amount, AMOUNT);
    assert_eq!(vf.source_chain_id, SOURCE_CHAIN_ID);
    assert_eq!(vf.bump, bump);

    let event: CctpMintVerified = extract_anchor_event(&meta.logs).expect("CctpMintVerified");
    assert_eq!(event.verified_fill, verified_fill);
    assert_eq!(event.route, dest.route);
    assert_eq!(event.fill_id, NONCE);
    assert_eq!(event.amount, AMOUNT);
    assert_eq!(event.expected_amount, AMOUNT);

    dest.finalize(&mut svm)
        .expect("the recorded fill finalizes");
    dest.assert_finalized(&svm);
}

#[test]
fn receive_cctp_mint_records_the_measured_vault_increase() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    mint_to(
        &mut svm,
        &dest.payer,
        &dest.payer,
        &dest.mint,
        &dest.route_vault,
        123,
    );

    let mut message = dest.message();
    message.max_fee = AMOUNT + 1;
    message.fee_executed = 17;
    dest.receive(&mut svm, &message)
        .expect("Circle mints when max_fee is not below the amount");

    assert_eq!(
        dest.snapshot(&svm),
        Snapshot {
            route_vault: 123 + AMOUNT - 17,
            custody: CUSTODY - AMOUNT,
            fee_recipient: 17,
            nonce_used: true,
            fill_recorded: true,
        }
    );
    let vf = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(vf.amount, AMOUNT - 17);
    assert_eq!(vf.expected_amount, AMOUNT - 17);
}

#[test]
fn recorded_fill_finalizes_after_circle_changes_its_signers() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    dest.receive(&mut svm, &dest.message())
        .expect("receive_cctp_mint should succeed");

    let [first, second] = sorted_attesters(
        SecretKey::parse(&[0x43; 32]).unwrap(),
        SecretKey::parse(&[0x44; 32]).unwrap(),
    );
    plant_transmitter_state(
        &mut svm,
        2,
        vec![attester_address(&first), attester_address(&second)],
    );

    dest.finalize(&mut svm)
        .expect("a recorded fill does not depend on Circle's current signers");
    dest.assert_finalized(&svm);
}

#[test]
fn receive_cctp_mint_uses_circles_signer_set_at_receive_time() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bytes = dest.message().encode();
    let rotated = SecretKey::parse(&[0x43; 32]).unwrap();
    plant_transmitter_state(&mut svm, 1, vec![attester_address(&rotated)]);

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes.clone(), dest.sign(&bytes)),
        &[],
        custom(CIRCLE_INVALID_ATTESTER_SIGNATURE),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    let attestation = sign_attestation(&bytes, &[&rotated]);
    send_ix(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes, attestation),
        &dest.payer,
        &[],
    )
    .expect("an attestation by the enabled attester mints and records");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
}

#[test]
fn receive_cctp_mint_needs_every_signature_after_threshold_increase() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bytes = dest.message().encode();
    let [first, second] = two_attesters();
    plant_transmitter_state(
        &mut svm,
        2,
        vec![attester_address(&first), attester_address(&second)],
    );

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(
            &dest.accounts(),
            bytes.clone(),
            sign_attestation(&bytes, &[&first]),
        ),
        &[],
        custom(CIRCLE_INVALID_ATTESTATION_LENGTH),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(
            &dest.accounts(),
            bytes.clone(),
            sign_attestation(&bytes, &[&second, &first]),
        ),
        &[],
        custom(CIRCLE_INVALID_SIGNATURE_ORDER_OR_DUPE),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    let attestation = sign_attestation(&bytes, &[&first, &second]);
    send_ix(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes, attestation),
        &dest.payer,
        &[],
    )
    .expect("two ordered signatures mint and record");
    assert!(dest.snapshot(&svm).fill_recorded);
}

#[test]
fn receive_cctp_mint_needs_exactly_the_threshold_after_decrease() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bytes = dest.message().encode();
    let [first, second] = two_attesters();
    plant_transmitter_state(
        &mut svm,
        1,
        vec![attester_address(&first), attester_address(&second)],
    );
    let two_signatures = sign_attestation(&bytes, &[&first, &second]);

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes.clone(), two_signatures.clone()),
        &[],
        custom(CIRCLE_INVALID_ATTESTATION_LENGTH),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    send_ix(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes, two_signatures[..65].to_vec()),
        &dest.payer,
        &[],
    )
    .expect("the first signature alone meets the lowered threshold");
    assert!(dest.snapshot(&svm).fill_recorded);
}

#[test]
fn burn_bound_to_the_route_caller_is_received_only_through_its_route() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let (other_route, _) =
        create_cctp_route_with_hash(&mut svm, &dest.payer, &dest.owner, dest.mint, [0x2B; 32]);
    let message = dest.bound_message();
    let bytes = message.encode();

    dest.assert_rejected(
        &mut svm,
        dest.third_party_receive_ix(bytes.clone(), dest.sign(&bytes)),
        &[],
        custom(CIRCLE_INVALID_DESTINATION_CALLER),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(
            &dest.accounts_for(&other_route),
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &[],
        custom(CIRCLE_INVALID_DESTINATION_CALLER),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );

    dest.receive(&mut svm, &message)
        .expect("the bound route's caller PDA satisfies Circle");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
    dest.finalize(&mut svm)
        .expect("the recorded fill finalizes");
}

#[test]
fn receive_cctp_mint_rejects_a_message_from_another_source_chain() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    plant_cctp_remote(&mut svm, &dest.mint, ETHEREUM_CCTP_DOMAIN);

    for source_domain in [ETHEREUM_CCTP_DOMAIN, 99] {
        let mut message = dest.message();
        message.source_domain = source_domain;
        let mut accounts = dest.accounts();
        (accounts.remote_token_messenger, accounts.token_pair) =
            cctp_remote_accounts(source_domain);
        let bytes = message.encode();
        dest.assert_rejected(
            &mut svm,
            receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
            &[],
            adapter_error(CctpAdapterError::SourceDomainMismatch),
            CCTP_ADAPTER_PROGRAM_ID,
        );
    }
}

#[test]
fn receive_cctp_mint_cannot_credit_or_record_for_another_route() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let (other_route, _) =
        create_cctp_route_with_hash(&mut svm, &dest.payer, &dest.owner, dest.mint, [0x2B; 32]);
    let other_vault = derive_ata(&other_route, &dest.mint);

    let mut for_other_route = dest.message();
    for_other_route.mint_recipient = other_vault;
    dest.assert_rejected(
        &mut svm,
        dest.receive_ix(&for_other_route),
        &[],
        minter_error(mock_cctp::TokenMessengerError::InvalidMintRecipient),
        CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
    );

    let bytes = for_other_route.encode();
    let mut accounts = dest.accounts();
    accounts.route_vault = other_vault;
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        adapter_error(CctpAdapterError::MintRecipientMismatch),
        CCTP_ADAPTER_PROGRAM_ID,
    );
    assert_eq!(fetch_token_balance(&svm, &other_vault), 0);

    send_ix(
        &mut svm,
        receive_cctp_mint_ix(
            &dest.accounts_for(&other_route),
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &dest.payer,
        &[],
    )
    .expect("the message's own route receives it");
    let vf = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(vf.route, other_route);
    assert_eq!(fetch_token_balance(&svm, &other_vault), AMOUNT);
    assert_eq!(fetch_token_balance(&svm, &dest.route_vault), 0);
}

#[test]
fn receive_cctp_mint_pins_both_circle_programs_and_the_route_caller() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let (other_route, _) =
        create_cctp_route_with_hash(&mut svm, &dest.payer, &dest.owner, dest.mint, [0x2B; 32]);
    let message = dest.message();
    let bytes = message.encode();

    let mut accounts = dest.accounts();
    accounts.message_transmitter_program = CCTP_TOKEN_MESSENGER_MINTER_V2_ID;
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        anchor_error(ErrorCode::ConstraintAddress),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let mut accounts = dest.accounts();
    accounts.token_messenger_minter_program = mock_swap::ID;
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        adapter_error(CctpAdapterError::InvalidRecipientProgram),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let mut accounts = dest.accounts();
    accounts.route_caller = derive_cctp_route_caller(&other_route);
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        anchor_error(ErrorCode::ConstraintSeeds),
        CCTP_ADAPTER_PROGRAM_ID,
    );
}

#[test]
fn receive_cctp_mint_rejects_a_message_for_another_receiver() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let mut message = dest.message();
    message.recipient = mock_swap::ID;

    dest.assert_rejected(
        &mut svm,
        dest.receive_ix(&message),
        &[],
        custom(CIRCLE_INVALID_RECIPIENT_PROGRAM),
        CCTP_MESSAGE_TRANSMITTER_V2_ID,
    );
}

#[test]
fn receive_cctp_mint_cannot_alias_the_vault_into_circles_accounts() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bytes = dest.message().encode();

    let mut accounts = dest.accounts();
    accounts.fee_recipient_token_account = dest.route_vault;
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        anchor_error(ErrorCode::ConstraintTokenOwner),
        CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
    );

    let mut accounts = dest.accounts();
    accounts.custody_token_account = dest.route_vault;
    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&accounts, bytes.clone(), dest.sign(&bytes)),
        &[],
        anchor_error(ErrorCode::ConstraintSeeds),
        CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
    );
}

#[test]
fn receive_cctp_mint_leaves_message_rules_to_circle() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    svm.warp_to_slot(1_000);

    let mut expired = dest.message();
    expired.expiration_block = 1_000;
    let mut fee_above_max = dest.message();
    fee_above_max.fee_executed = MAX_FEE + 1;
    let mut fee_takes_everything = dest.message();
    fee_takes_everything.max_fee = AMOUNT;
    fee_takes_everything.fee_executed = AMOUNT;
    let mut below_minimum_finality = dest.message();
    below_minimum_finality.finality_threshold_executed = 499;

    use mock_cctp::TokenMessengerError as Circle;
    for (message, expected) in [
        (expired, Circle::MessageExpired),
        (fee_above_max, Circle::FeeExceedsMaxFee),
        (fee_takes_everything, Circle::FeeExceedsAmount),
        (below_minimum_finality, Circle::UnsupportedFinalityThreshold),
    ] {
        dest.assert_rejected(
            &mut svm,
            dest.receive_ix(&message),
            &[],
            minter_error(expected),
            CCTP_TOKEN_MESSENGER_MINTER_V2_ID,
        );
    }

    let mut fast = dest.message();
    fast.finality_threshold_executed = FINALITY_THRESHOLD_FAST;
    fast.expiration_block = 1_001;
    fast.fee_executed = MAX_FEE;
    dest.receive(&mut svm, &fast)
        .expect("an unexpired fast message with the full fee mints");
    let vf = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(vf.amount, AMOUNT - MAX_FEE);
}

#[test]
fn receive_cctp_mint_rejects_a_truncated_message() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let mut bytes = dest.message().encode();
    bytes.truncate(147);

    dest.assert_rejected(
        &mut svm,
        receive_cctp_mint_ix(&dest.accounts(), bytes.clone(), dest.sign(&bytes)),
        &[],
        adapter_error(CctpAdapterError::MalformedMessage),
        CCTP_ADAPTER_PROGRAM_ID,
    );
}

#[test]
fn receive_cctp_mint_cannot_replay_a_received_message() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    dest.receive(&mut svm, &dest.message())
        .expect("first receive succeeds");

    let failure = {
        let before = dest.snapshot(&svm);
        let failure = dest
            .receive(&mut svm, &dest.message())
            .expect_err("the fill record already exists");
        assert_eq!(dest.snapshot(&svm), before);
        failure
    };
    assert_eq!(failure.err, custom(SYSTEM_PROGRAM_ACCOUNT_IN_USE));
    assert_eq!(
        failing_program(&failure.meta.logs),
        solana_system_interface::program::ID
    );
}

#[test]
fn receive_cctp_mint_requires_a_vault_increase() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    mint_to(
        &mut svm,
        &dest.payer,
        &dest.payer,
        &dest.mint,
        &dest.route_vault,
        AMOUNT,
    );
    svm.add_builtin(CCTP_MESSAGE_TRANSMITTER_V2_ID, |program, name| {
        program.register_function(
            name,
            (
                |mut handle, _, _, _, _, _| {
                    // SAFETY: this callback holds the only VM handle during the call.
                    unsafe {
                        handle.with_vm(|vm| {
                            vm.context().compute_meter.consume_checked(1).unwrap();
                            vm.program_result = Ok(0).into();
                        })
                    };
                },
                |_| {},
            ),
        )
    });

    let before = dest.snapshot(&svm);
    let failure = dest
        .receive(&mut svm, &dest.message())
        .expect_err("no vault increase, no fill");
    assert_eq!(failure.err, adapter_error(CctpAdapterError::NothingMinted));
    assert!(failure
        .meta
        .logs
        .contains(&format!("Program {CCTP_MESSAGE_TRANSMITTER_V2_ID} success")));
    assert_eq!(dest.snapshot(&svm), before);
}

#[test]
fn receive_cctp_mint_ignores_circle_state_growth_and_extra_accounts() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let transmitter_state = derive_transmitter_state_pda();
    let mut account = svm.get_account(&transmitter_state).unwrap();
    account.data.push(0);
    account.lamports = svm.minimum_balance_for_rent_exemption(account.data.len());
    svm.set_account(transmitter_state, account).unwrap();

    let received_elsewhere = [0x78; 32];
    plant_used_nonce(&mut svm, received_elsewhere, true);
    let bytes = sample_cctp_message(
        received_elsewhere,
        &dest.route,
        &dest.mint,
        AMOUNT,
        MAX_FEE,
        0,
    )
    .encode();
    dest.assert_rejected(
        &mut svm,
        verify_cctp_mint_ix(
            &dest.owner.pubkey(),
            &dest.route,
            received_elsewhere,
            bytes.clone(),
            dest.sign(&bytes),
        ),
        &[&dest.owner],
        adapter_error(CctpAdapterError::InvalidTransmitterState),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    let mut ix = dest.receive_ix(&dest.message());
    ix.accounts
        .push(AccountMeta::new(Pubkey::new_unique(), false));
    let meta = send_ix_with_meta(&mut svm, ix, &dest.payer, &[])
        .expect("receive_cctp_mint should succeed");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
    let accounts_per_call: Vec<usize> = meta.inner_instructions[0]
        .iter()
        .filter(|inner| inner.stack_height == 2)
        .map(|inner| inner.instruction.accounts.len())
        .collect();
    assert_eq!(
        accounts_per_call,
        [2, 20],
        "the fill record's creation, then Circle's own account list"
    );
}

#[test]
fn receive_cctp_mint_on_a_paused_route_records_but_does_not_release() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    dest.pause_route(&mut svm);

    dest.receive(&mut svm, &dest.message())
        .expect("a paused route still receives and records");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);

    let failure = dest
        .finalize(&mut svm)
        .expect_err("a paused route does not finalize");
    assert_eq!(failure.err, custom_error(SraError::RoutePaused));
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT);
}
