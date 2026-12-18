use super::*;

#[test]
fn receive_and_finalize_fit_one_v1_transaction() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let bytes = dest.message().encode();
    let ixs = [
        receive_cctp_mint_ix(&dest.accounts(), bytes, vec![0u8; 2 * 65]),
        dest.finalize_ix(),
    ];

    for (label, ixs, expected_size, expected_accounts) in [
        ("receive", &ixs[..1], 1_333, 21),
        ("receive+finalize", &ixs[..], 1_579, 26),
    ] {
        let transaction = build_v1_transaction(
            &dest.payer,
            &[],
            ixs,
            svm.latest_blockhash(),
            DEFAULT_V1_CONFIG,
        )
        .expect("must fit a v1 transaction");
        let size = serialized_v1_len(&transaction);
        let accounts = transaction.message.static_account_keys().len();
        println!("dest CCTP {label} v1: {size} bytes, {accounts} accounts");
        assert_eq!(size, expected_size);
        assert_eq!(accounts, expected_accounts);
    }
}

#[test]
fn owner_bound_receive_and_finalize_fit_one_v1_transaction() {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let mut accounts = dest.accounts();
    accounts.caller = dest.owner.pubkey();
    let ixs = [
        receive_cctp_mint_ix(&accounts, dest.bound_message().encode(), vec![0u8; 2 * 65]),
        dest.finalize_ix(),
    ];
    let transaction = build_v1_transaction(
        &dest.payer,
        &[&dest.owner],
        &ixs,
        svm.latest_blockhash(),
        DEFAULT_V1_CONFIG,
    )
    .expect("owner-bound receive and finalize fit a v1 transaction");
    assert_eq!(serialized_v1_len(&transaction), 1_675);
    assert_eq!(transaction.message.static_account_keys().len(), 27);
}

fn receive_and_finalize_under_budget(signatures: usize) {
    let mut svm = setup_svm();
    let dest = setup(&mut svm);
    let attesters = two_attesters();
    plant_transmitter_state(
        &mut svm,
        signatures as u32,
        attesters.iter().map(attester_address).collect(),
    );
    let bytes = dest.message().encode();
    let signers: Vec<&SecretKey> = attesters.iter().take(signatures).collect();
    let attestation = sign_attestation(&bytes, &signers);

    let consumed = send_instructions_with_config(
        &mut svm,
        &[
            receive_cctp_mint_ix(&dest.accounts(), bytes, attestation),
            dest.finalize_ix(),
        ],
        &dest.payer,
        &[],
        v1_config_with_compute_limit(1_400_000),
    )
    .expect("receive + finalize must execute")
    .compute_units_consumed;

    dest.assert_finalized(&svm);
    println!("dest CCTP receive+finalize ({signatures} sig): {consumed} CU");
    assert!(
        consumed <= u64::from(DEST_CU_BUDGET),
        "{consumed} CU exceeds the {DEST_CU_BUDGET} CU budget"
    );
}

#[test]
fn receive_and_finalize_under_cu_budget_one_signature() {
    receive_and_finalize_under_budget(1);
}

#[test]
fn receive_and_finalize_under_cu_budget_two_signatures() {
    receive_and_finalize_under_budget(2);
}
