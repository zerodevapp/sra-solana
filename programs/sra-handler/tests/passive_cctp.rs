mod common;

use common::*;
use hex_literal::hex;
use solana_instruction_error::InstructionError;
use solana_signer::Signer;
use solana_transaction_error::TransactionError;
use sra_cctp_adapter::CctpAdapterError;
use sra_common::{
    abi::u256_from_u64, constants::FINALITY_THRESHOLD_FAST, source_deposit::CctpDepositParams,
};

#[test]
fn passive_cctp_happy_path() {
    let mut svm = setup_svm();
    let fx = PassiveFixture::new(&mut svm);
    set_source_balance(&mut svm, &fx, 2_000_000);
    let fee_ata = enable_protocol_fee(&mut svm, &fx, 30, false, false);
    let params = fee_params(&fx, 3_000);
    let (execute_ix, event_data) = execute_deposit_cctp_ix(
        &fx.payer.pubkey(),
        &fx,
        &CctpDepositParams::from_prepare(&params, 1_000, FINALITY_THRESHOLD_FAST).unwrap(),
    );
    let trigger = trigger_ix(
        &fx.payer.pubkey(),
        &fx.initiator.pubkey(),
        &fx.accounts,
        &fx.address_book_entry(fx.target_chain_id, &fx.target_token),
        Some(fee_ata),
        params.clone(),
        &execute_ix,
    );
    svm.expire_blockhash();
    let tx = build_v1_transaction(
        &fx.payer,
        &[&fx.initiator, &event_data],
        &[trigger, execute_ix],
        svm.latest_blockhash(),
        DEFAULT_V1_CONFIG,
    )
    .unwrap();
    assert!(!signer_keys(&tx).contains(&fx.owner.pubkey()));
    assert_eq!(tx.signatures.len(), 3);
    let fee_before = fetch_token_balance(&svm, &fee_ata);
    let metadata = svm.send_transaction(tx).unwrap();
    assert_eq!(fetch_token_balance(&svm, &fx.accounts.sra_vault), 1_000_000);
    assert_eq!(fetch_token_balance(&svm, &fee_ata), fee_before + 3_000);
    assert_eq!(fetch_token_balance(&svm, &fx.accounts.adapter_custody), 0);
    assert_eq!(
        fetch_sent_deposit_for_burn(&svm, &event_data.pubkey()).amount,
        997_000
    );
    assert_eq!(fetch_sra_config(&svm, &fx.sra_config).deposit_nonce, 1);
    let triggered = extract_deposit_triggered(&metadata.logs).unwrap();
    assert_eq!(triggered.sra_config, fx.sra_config);
    assert_eq!(triggered.initiator, fx.initiator.pubkey());
    assert_eq!(triggered.source_mint, fx.source_mint);
    assert_eq!(triggered.adapter_program, CCTP_ADAPTER_PROGRAM_ID);
    assert_eq!(triggered.nonce, 0);
    assert_eq!(triggered.input_amount, 1_000_000);
    assert_eq!(triggered.protocol_fee_amount, 3_000);
    assert_eq!(triggered.output_amount, u256_from_u64(FEE_TEST_OUTPUT));
    assert_eq!(triggered.target_chain_id, params.target_chain_id);
    assert_eq!(triggered.recipient, params.recipient);
    assert_eq!(triggered.target_token, params.target_token);
    let executed =
        extract_anchor_event::<sra_cctp_adapter::events::CctpDepositExecuted>(&metadata.logs)
            .unwrap();
    assert_eq!(executed.nonce, 0);
    assert_eq!(executed.destination_domain, 3);
    assert_eq!(executed.target_token, dest_e2e::ARBITRUM_USDC);
}

/// Mainnet vectors from Circle's domain and native USDC registries: chain id,
/// CCTP domain, USDC address. Kept apart from the adapter's own table so a
/// wrong row there fails here.
/// <https://developers.circle.com/cctp/cctp-supported-blockchains>,
/// <https://developers.circle.com/stablecoins/usdc-contract-addresses>.
const NATIVE_USDC_CORRIDORS: [(u64, u32, [u8; 20]); 12] = [
    (1, 0, hex!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48")), // Ethereum
    (43_114, 1, hex!("b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e")), // Avalanche
    (10, 2, hex!("0b2c639c533813f4aa9d7837caf62653d097ff85")), // OP Mainnet
    (42_161, 3, hex!("af88d065e77c8cc2239327c5edb3a432268e5831")), // Arbitrum One
    (8_453, 6, hex!("833589fcd6edb6e08f4c7c32d4f71b54bda02913")), // Base
    (137, 7, hex!("3c499c542cef5e3811e1192ce70d8cc03d5c3359")), // Polygon PoS
    (130, 10, hex!("078d782b760474a361dda0af3839290b0ef57ad6")), // Unichain
    (59_144, 11, hex!("176211869ca2b568f2a7d4ee941e073a821ee1ff")), // Linea
    (146, 13, hex!("29219dd400f2bf60e5a23d13be72b486d4038894")), // Sonic
    (480, 14, hex!("79a02482a880bce3f13e09da970dc34db4cd24d1")), // World Chain
    (999, 19, hex!("b88339cb7199b77e23db6e890353e22632ba630f")), // HyperEVM
    (57_073, 21, hex!("2d270e6886d130d724215a266106e6832161eaed")), // Ink
];

/// Every supported corridor, deposited through the compiled adapter. The
/// vectors in `sra-common` run on the host only, and this mapping has diverged
/// between host and SBF builds before.
#[test]
fn passive_cctp_accepts_native_usdc_on_every_supported_chain() {
    for (chain, domain, address) in NATIVE_USDC_CORRIDORS {
        let mut usdc = [0; 32];
        usdc[12..].copy_from_slice(&address);
        let mut svm = setup_svm();
        let fx = PassiveFixture::new_with_target(&mut svm, chain, usdc);
        let mut params = sample_prepare_params(usdc);
        params.target_chain_id = chain;
        let (trigger, execute, event) =
            cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
        let metadata = send_instructions(
            &mut svm,
            &[trigger, execute],
            &fx.payer,
            &[&fx.initiator, &event],
        )
        .unwrap_or_else(|error| panic!("chain {chain}: {:?}", error.err));
        let executed =
            extract_anchor_event::<sra_cctp_adapter::events::CctpDepositExecuted>(&metadata.logs)
                .unwrap();
        assert_eq!(executed.destination_domain, domain, "chain {chain}");
        assert_eq!(executed.target_token, usdc, "chain {chain}");
        assert_eq!(
            fetch_sent_deposit_for_burn(&svm, &event.pubkey()).destination_domain,
            domain,
            "chain {chain}"
        );
    }
}

#[test]
fn passive_cctp_requires_native_usdc_and_its_decimals() {
    // The owner commits Arbitrum USDC in both cases: wrong asset on Base,
    // right asset with understated decimals on Arbitrum. Both pass trigger.
    for (chain, decimals) in [(8_453, 6), (42_161, 5)] {
        let mut svm = setup_svm();
        let fx = PassiveFixture::new_with_target_chain(&mut svm, chain);
        if decimals != 6 {
            setup_address_book_entry(
                &mut svm,
                &fx.payer,
                &fx.owner,
                &fx.address_book_root,
                &fx.source_mint,
                chain,
                fx.target_token,
                decimals,
            );
        }
        let mut params = sample_prepare_params(fx.target_token);
        params.target_chain_id = chain;
        let (trigger, execute, event) =
            cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
        let error = assert_rejected_unchanged(
            &mut svm,
            &fx,
            &[trigger, execute],
            &[&fx.initiator, &event],
            Some(event.pubkey()),
            "invalid destination asset",
        );
        assert_eq!(
            error,
            TransactionError::InstructionError(
                1,
                InstructionError::Custom(CctpAdapterError::InvalidDestinationUsdc.into())
            )
        );
    }
}

#[test]
fn passive_cctp_requires_the_triggers_address_book_entry() {
    let mut svm = setup_svm();
    let fx = PassiveFixture::new(&mut svm);
    let other_entry = setup_address_book_entry(
        &mut svm,
        &fx.payer,
        &fx.owner,
        &fx.address_book_root,
        &fx.source_mint,
        fx.target_chain_id,
        evm_bytes32(0xAB),
        6,
    );
    let params = sample_prepare_params(fx.target_token);
    let (trigger, mut execute, event) =
        cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
    execute.accounts.last_mut().unwrap().pubkey = other_entry;
    let error = assert_rejected_unchanged(
        &mut svm,
        &fx,
        &[trigger, execute],
        &[&fx.initiator, &event],
        Some(event.pubkey()),
        "wrong address book entry",
    );
    assert_eq!(
        error,
        TransactionError::InstructionError(
            1,
            InstructionError::Custom(anchor_lang::error::ErrorCode::ConstraintSeeds as u32)
        )
    );
}

#[test]
fn passive_cctp_rejects_unsupported_target_chain_atomically() {
    let mut svm = setup_svm();
    let fx = PassiveFixture::new_with_target_chain(&mut svm, 56);
    let mut params = sample_prepare_params(fx.target_token);
    params.target_chain_id = 56;
    let (trigger, execute, event) = cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
    let error = assert_rejected_unchanged(
        &mut svm,
        &fx,
        &[trigger, execute],
        &[&fx.initiator, &event],
        Some(event.pubkey()),
        "unsupported CCTP target chain must reject",
    );
    assert_eq!(
        error,
        TransactionError::InstructionError(
            1,
            InstructionError::Custom(CctpAdapterError::UnsupportedChain.into()),
        )
    );
}

#[test]
fn passive_cctp_finality_and_quote_matrix() {
    let mut svm = setup_svm();
    let fx = PassiveFixture::new(&mut svm);
    let params = sample_prepare_params(fx.target_token);
    for finality in [0, 1, 999, 1001, 1999, 2001] {
        let cctp = CctpDepositParams::from_prepare(&params, 0, finality).unwrap();
        let (trigger, execute, event) = cctp_pair(&fx, params.clone(), cctp, None);
        assert_rejected_unchanged(
            &mut svm,
            &fx,
            &[trigger, execute],
            &[&fx.initiator, &event],
            Some(event.pubkey()),
            "non-canonical CCTP finality must reject",
        );
    }

    for max_fee in [1_000_000, 1_000_001] {
        let cctp = CctpDepositParams::from_prepare(&params, max_fee, 1_000).unwrap();
        let (trigger, execute, event) = cctp_pair(&fx, params.clone(), cctp, None);
        assert_rejected_unchanged(
            &mut svm,
            &fx,
            &[trigger, execute],
            &[&fx.initiator, &event],
            Some(event.pubkey()),
            "CCTP max fee at or above net must reject",
        );
    }

    let mut excessive_output = params.clone();
    excessive_output.output_amount = u256_from_u64(999_001);
    let cctp = CctpDepositParams::from_prepare(&excessive_output, 1_000, 1_000).unwrap();
    let (trigger, execute, event) = cctp_pair(&fx, excessive_output, cctp, None);
    assert_rejected_unchanged(
        &mut svm,
        &fx,
        &[trigger, execute],
        &[&fx.initiator, &event],
        Some(event.pubkey()),
        "CCTP output above net minus max fee must reject",
    );
}

#[test]
fn passive_cctp_rejects_noncanonical_mint() {
    let mut svm = setup_svm();
    let base = PassiveFixture::new(&mut svm);
    let other_mint = create_mint(&mut svm, &base.payer, &base.payer.pubkey(), 6);
    let across_state = funded_keypair(&mut svm, SOL).pubkey();
    let across_vault = create_ata(&mut svm, &base.payer, &across_state, &other_mint);
    let other = PassiveFixture::for_mint(
        &mut svm,
        &base,
        other_mint,
        CCTP_ADAPTER_PROGRAM_ID,
        across_state,
        across_vault,
    );
    let params = sample_prepare_params(other.target_token);
    let (trigger, execute, event) =
        cctp_pair(&other, params.clone(), cctp_params_for(&params), None);
    assert_rejected_unchanged(
        &mut svm,
        &other,
        &[trigger, execute],
        &[&other.initiator, &event],
        Some(event.pubkey()),
        "noncanonical CCTP mint must reject",
    );
}

#[test]
fn passive_cctp_reused_event_signer_rolls_back() {
    let mut svm = setup_svm();
    let fx = PassiveFixture::new(&mut svm);
    let params = sample_prepare_params(fx.target_token);
    let (trigger, execute, event) = cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
    send_instructions(
        &mut svm,
        &[trigger, execute],
        &fx.payer,
        &[&fx.initiator, &event],
    )
    .unwrap();

    let (_, mut execute, _) = cctp_pair(&fx, params.clone(), cctp_params_for(&params), None);
    execute.accounts[13].pubkey = event.pubkey();
    let trigger = trigger_ix(
        &fx.payer.pubkey(),
        &fx.initiator.pubkey(),
        &fx.accounts,
        &fx.address_book_entry(fx.target_chain_id, &fx.target_token),
        None,
        params,
        &execute,
    );
    assert_rejected_unchanged(
        &mut svm,
        &fx,
        &[trigger, execute],
        &[&fx.initiator, &event],
        Some(event.pubkey()),
        "reused Circle event signer must reject",
    );
}
