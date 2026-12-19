use super::*;

struct ThirdPartyMint {
    dest: Dest,
    bytes: Vec<u8>,
    mint_time_attestation: Vec<u8>,
}

fn third_party_mint(svm: &mut LiteSVM, threshold: usize) -> ThirdPartyMint {
    let dest = setup(svm);
    let attesters = two_attesters();
    plant_transmitter_state(
        svm,
        threshold as u32,
        attesters.iter().map(attester_address).collect(),
    );
    let bytes = dest.message().encode();
    let signers: Vec<&SecretKey> = attesters.iter().take(threshold).collect();
    let mint_time_attestation = sign_attestation(&bytes, &signers);
    send_ix(
        svm,
        dest.third_party_receive_ix(bytes.clone(), mint_time_attestation.clone()),
        &dest.payer,
        &[],
    )
    .expect("anyone may receive an unbound burn");
    assert_eq!(
        dest.snapshot(svm),
        Snapshot {
            route_vault: AMOUNT,
            custody: CUSTODY - AMOUNT,
            fee_recipient: 0,
            nonce_used: true,
            fill_recorded: false,
        }
    );
    ThirdPartyMint {
        dest,
        bytes,
        mint_time_attestation,
    }
}

impl ThirdPartyMint {
    fn verify(&self, svm: &mut LiteSVM, attestation: Vec<u8>) -> TxResult {
        self.dest.verify(svm, self.bytes.clone(), attestation)
    }

    fn assert_unverified_in_vault(&self, svm: &mut LiteSVM) {
        let dest = &self.dest;
        dest.assert_rejected(
            svm,
            verify_cctp_mint_ix(
                &dest.owner.pubkey(),
                &dest.route,
                NONCE,
                self.bytes.clone(),
                self.mint_time_attestation.clone(),
            ),
            &[&dest.owner],
            adapter_error(CctpAdapterError::InvalidAttestation),
            CCTP_ADAPTER_PROGRAM_ID,
        );
        dest.assert_rejected(
            svm,
            dest.finalize_ix(),
            &[],
            custom_error(SraError::AdapterNotAllowed),
            PROGRAM_ID,
        );
        assert_eq!(dest.snapshot(svm).route_vault, AMOUNT);
    }
}

#[test]
fn mint_received_by_a_third_party_is_recorded_by_verify_cctp_mint() {
    let mut svm = setup_svm();
    let fx = third_party_mint(&mut svm, 1);

    fx.dest.assert_rejected(
        &mut svm,
        fx.dest.receive_ix(&fx.dest.message()),
        &[],
        custom(SYSTEM_PROGRAM_ACCOUNT_IN_USE),
        solana_system_interface::program::ID,
    );

    fx.verify(&mut svm, fx.mint_time_attestation.clone())
        .expect("the received mint verifies");
    let vf = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(vf.amount, AMOUNT);
    assert_eq!(vf.expected_amount, AMOUNT - MAX_FEE);
    fx.dest
        .finalize(&mut svm)
        .expect("the recorded fill finalizes");
    fx.dest.assert_finalized(&svm);
}

#[test]
fn zero_caller_fee_variant_requires_the_route_owner() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let mut executed = dest.message();
    executed.fee_executed = 2_500;
    let executed_bytes = executed.encode();
    send_ix(
        &mut svm,
        dest.third_party_receive_ix(executed_bytes.clone(), dest.sign(&executed_bytes)),
        &dest.payer,
        &[],
    )
    .expect("zero-caller burn received directly");
    assert_eq!(dest.snapshot(&svm).route_vault, AMOUNT - 2_500);

    let fee_free_bytes = dest.message().encode();
    dest.assert_rejected(
        &mut svm,
        verify_cctp_mint_ix(
            &dest.payer.pubkey(),
            &dest.route,
            NONCE,
            fee_free_bytes.clone(),
            dest.sign(&fee_free_bytes),
        ),
        &[],
        adapter_error(CctpAdapterError::RouteOwnerRequired),
        CCTP_ADAPTER_PROGRAM_ID,
    );

    dest.verify(&mut svm, executed_bytes.clone(), dest.sign(&executed_bytes))
        .expect("owner records the executed message");
    let fill = fetch_cctp_verified_fill(&svm, &derive_cctp_verified_fill_pda(&NONCE).0);
    assert_eq!(fill.amount, AMOUNT - 2_500);
    dest.finalize(&mut svm).expect("delivered amount finalizes");
    dest.assert_finalized(&svm);
    assert_eq!(dest.snapshot(&svm).route_vault, 0);
}

#[test]
fn third_party_mint_cannot_be_verified_after_attester_rotation() {
    let mut svm = setup_svm();
    let fx = third_party_mint(&mut svm, 1);
    let mint_time_attesters: Vec<Pubkey> = two_attesters().iter().map(attester_address).collect();

    let rotated = SecretKey::parse(&[0x44; 32]).unwrap();
    plant_transmitter_state(&mut svm, 1, vec![attester_address(&rotated)]);
    fx.assert_unverified_in_vault(&mut svm);

    plant_transmitter_state(&mut svm, 1, mint_time_attesters);
    fx.verify(&mut svm, fx.mint_time_attestation.clone())
        .expect("the same bytes verify under the mint-time attester set");
}

#[test]
fn third_party_mint_cannot_be_verified_after_threshold_increase() {
    let mut svm = setup_svm();
    let fx = third_party_mint(&mut svm, 1);
    let attesters: Vec<Pubkey> = two_attesters().iter().map(attester_address).collect();

    plant_transmitter_state(&mut svm, 2, attesters.clone());
    fx.assert_unverified_in_vault(&mut svm);

    plant_transmitter_state(&mut svm, 1, attesters);
    fx.verify(&mut svm, fx.mint_time_attestation.clone())
        .expect("the same bytes verify under the mint-time threshold");
}

#[test]
fn third_party_mint_needs_a_truncated_attestation_after_threshold_decrease() {
    let mut svm = setup_svm();
    let fx = third_party_mint(&mut svm, 2);
    assert_eq!(fx.mint_time_attestation.len(), 130);

    plant_transmitter_state(
        &mut svm,
        1,
        two_attesters().iter().map(attester_address).collect(),
    );
    fx.assert_unverified_in_vault(&mut svm);

    fx.verify(&mut svm, fx.mint_time_attestation[..65].to_vec())
        .expect("the first signature alone satisfies the lowered threshold");
    fx.dest
        .finalize(&mut svm)
        .expect("the recorded fill finalizes");
    fx.dest.assert_finalized(&svm);
}
