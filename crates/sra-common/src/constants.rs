use anchor_lang::prelude::Pubkey;
use anchor_lang::pubkey;
use hex_literal::hex;

/// Max adapter program IDs per SraConfig or SolanaSraRoute.
/// Solana-specific: bounds Vec<Pubkey> size for rent calculation.
/// EVM has no equivalent limit (uses linked list).
pub const MAX_ADAPTERS: usize = 8;

/// Max executor pubkeys per route (bounds account size); distinct from `MAX_ADAPTERS`.
pub const MAX_EXECUTORS: usize = 8;

/// Max actions in a destination route's committed `action_config`.
/// Solana-specific: bounds the route account size and the per-fill action list
/// re-supplied as instruction data. EVM has no equivalent limit.
pub const MAX_ACTION_IDXS: usize = 4;

/// Max account slots in a `VerifiedCpi` action's committed account template.
/// Bounds the per-action template (and thus the route's committed action config)
/// for both `InitSpace` and DoS, and gives the executor a fixed ceiling when it
/// resolves the template against the supplied accounts. Sized to cover the
/// heaviest planned inner CPI — its named accounts plus relayer-supplied routing
/// slots; confirm against the real inner-CPI account count before committing a
/// new dynamic-CPI template.
pub const MAX_TEMPLATE_SLOTS: usize = 32;

/// Max account slots summed over a route's `VerifiedCpi` templates. Keeps every
/// admitted route's `execute_actions` / `retry_actions` transaction, signed and
/// paid by one key, within the native-v1 limits (4,096 bytes, 64 inline
/// addresses) when each `VerifiedCpi` carries at most 256 bytes of runtime data,
/// even if every slot is a distinct account.
pub const MAX_ROUTE_TEMPLATE_SLOTS: usize = 42;

/// Basis points denominator (100% = 10,000 bps).
/// Matches EVM `BPS_DENOMINATOR` in Constants.sol.
pub const BPS_DENOMINATOR: u16 = 10_000;

/// Max fee in basis points (10%). Bounds the default fee, the per-deposit
/// override, and per-mint tier brackets. Matches the EVM `MAX_FEE_BPS` bound
/// enforced in BaseHandler.sol `setProtocolFee` / `setAssetFeeConfigs`.
pub const MAX_FEE_BPS: u16 = 1_000;

/// Sentinel for "no per-deposit fee override".
pub const NO_FEE_BPS_OVERRIDE: u16 = u16::MAX;

/// Max slippage in basis points (100%).
/// Matches the EVM `slippageBps <= BPS_DENOMINATOR` bound enforced in
/// SRAHandler.sol `_onInstall` / `setSlippagePolicy`.
pub const MAX_SLIPPAGE_BPS: u16 = BPS_DENOMINATOR;

/// Protocol-internal Solana identity: the self-route guard in
/// `SourceHandlerData::validate` and the signed-quote domain separator. The
/// value is Across's registered Solana chain id — the Across adapter's relay
/// hash depends on it, so it must equal the SVM Spoke Pool's `state.chain_id`
/// (pinned by the destination Surfpool E2E). CCTP corridors are keyed by
/// [`cctp_domain_for_chain`] instead; both adapters are in service.
///
/// Network-selected: mainnet by default, devnet under `--features devnet`.
#[cfg(not(feature = "devnet"))]
pub const SOLANA_CHAIN_ID: u64 = 34_268_394_551_451;
// TODO(devnet): VERIFY against the devnet SVM Spoke Pool's on-chain `state.chain_id`
// (and Across's published devnet chain ID) before relying on the destination fill
// path — the relay hash is derived from this value. Sourced from docs.across.to's
// Solana Devnet row; unverified on-chain.
#[cfg(feature = "devnet")]
pub const SOLANA_CHAIN_ID: u64 = 133_268_194_659_241;

/// USDC mint on Solana mainnet. Enforced by the mainnet-only CCTP source adapter.
pub const USDC_MINT: Pubkey = pubkey!("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");

/// Across SVM SpokePool program ID. Enforced on-chain via `#[account(address = ...)]`
/// and folded into the deposit-delegate PDA seed, so it is baked into the binary.
/// Network-selected: mainnet by default, devnet under `--features devnet`.
#[cfg(not(feature = "devnet"))]
pub const ACROSS_SPOKE_POOL_ID: Pubkey = pubkey!("DLv3NggMiSaef97YCkew5xKUHDh13tVGZ7tydt3ZeAru");
#[cfg(feature = "devnet")]
pub const ACROSS_SPOKE_POOL_ID: Pubkey = pubkey!("JAZWcGrpSWNPTBj8QtJ9UyQqhJCDhG9GJkDeMf5NQBiq");

/// Min Across `fill_deadline_offset` (seconds): too short forces instant expiry
/// and strands the refund in `adapter_custody`.
pub const MIN_FILL_DEADLINE_OFFSET: u32 = 300;

/// Circle CCTP v2 program IDs. Enforced on-chain via
/// `#[account(address = ...)]` in the CCTP adapter. The CCTP corridor is
/// mainnet-only — no constant in this section is network-selected.
pub const CCTP_TOKEN_MESSENGER_MINTER_V2_ID: Pubkey =
    pubkey!("CCTPV2vPZJS2u2BBsUoscuikbYjnpFmbFsvVuJdgUMQe");
pub const CCTP_MESSAGE_TRANSMITTER_V2_ID: Pubkey =
    pubkey!("CCTPV2Sm4AdWt5296sk4P66VBZ7bEhcARwFaaS9YPbeC");

/// Solana's own CCTP domain — never a destination in the chain ↔ domain table.
pub const SOLANA_CCTP_DOMAIN: u32 = 5;

/// CCTP v2 `min_finality_threshold` bounds: 1000 = fast transfer (soft
/// finality, fee ≥ 1bp), 2000 = standard transfer (hard finality).
pub const FINALITY_THRESHOLD_FAST: u32 = 1000;
pub const FINALITY_THRESHOLD_FINALIZED: u32 = 2000;

/// CCTP destination domain and native USDC address for a supported chain.
/// Addresses: <https://developers.circle.com/stablecoins/usdc-contract-addresses>.
///
/// Mainnet-only (the CCTP corridor has no devnet support) and mirrors sra-stx
/// `CCTPAdapter.getDomainForChain` exactly, including its deliberate BNB (56)
/// omission — CCTP v2 on BNB is USYC-only and SRA is USDC-only.
///
/// Scalar `match`es, deliberately: walking a `&[(u64, u32)]` const table here
/// miscompiled under the SBF target (platform-tools v1.52 returned the first
/// row for every input at runtime; host builds were correct), caught by the
/// destination LiteSVM suite — which, exercising both directions on-chain, is
/// the regression pin. The host-side round-trip test pins the two matches to
/// each other.
pub fn cctp_destination(chain_id: u64) -> Option<(u32, [u8; 32])> {
    let (domain, address) = match chain_id {
        1 => (0, hex!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48")), // Ethereum
        43_114 => (1, hex!("B97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E")), // Avalanche
        10 => (2, hex!("0b2C639c533813f4Aa9D7837CAf62653d097Ff85")), // OP Mainnet
        42_161 => (3, hex!("af88d065e77c8cC2239327C5EDb3A432268e5831")), // Arbitrum One
        8_453 => (6, hex!("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913")), // Base
        137 => (7, hex!("3c499c542cEF5E3811e1192ce70d8cC03d5c3359")), // Polygon PoS
        130 => (10, hex!("078D782b760474a361dDA0AF3839290b0EF57AD6")), // Unichain
        59_144 => (11, hex!("176211869cA2b568f2A7D4EE941E073a821EE1ff")), // Linea
        146 => (13, hex!("29219dd400f2Bf60E5a23d13Be72B486D4038894")), // Sonic
        480 => (14, hex!("79A02482A880bCe3F13E09da970dC34dB4cD24D1")), // World Chain
        999 => (19, hex!("b88339CB7199b77E23DB6E890353E22632Ba630f")), // HyperEVM
        57_073 => (21, hex!("2D270e6886d130D724215A266106e6832161EAEd")), // Ink
        _ => return None,
    };
    let mut usdc = [0; 32];
    usdc[12..].copy_from_slice(&address);
    Some((domain, usdc))
}

pub fn cctp_domain_for_chain(chain_id: u64) -> Option<u32> {
    cctp_destination(chain_id).map(|(domain, _)| domain)
}

/// Exact inverse of [`cctp_domain_for_chain`] (same rows, keyed by domain).
pub fn chain_id_for_cctp_domain(domain: u32) -> Option<u64> {
    match domain {
        0 => Some(1),
        1 => Some(43_114),
        2 => Some(10),
        3 => Some(42_161),
        6 => Some(8_453),
        7 => Some(137),
        10 => Some(130),
        11 => Some(59_144),
        13 => Some(146),
        14 => Some(480),
        19 => Some(999),
        21 => Some(57_073),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins the network-selected constants to the active build feature. Fails if
    /// the `devnet` feature-forward is broken (wrong network's constant compiled in)
    /// — run under both `cargo test` and `cargo test --features devnet`.
    #[test]
    fn network_constants_match_active_feature() {
        #[cfg(feature = "devnet")]
        {
            assert_eq!(
                ACROSS_SPOKE_POOL_ID,
                pubkey!("JAZWcGrpSWNPTBj8QtJ9UyQqhJCDhG9GJkDeMf5NQBiq")
            );
            assert_eq!(SOLANA_CHAIN_ID, 133_268_194_659_241);
        }
        #[cfg(not(feature = "devnet"))]
        {
            assert_eq!(
                ACROSS_SPOKE_POOL_ID,
                pubkey!("DLv3NggMiSaef97YCkew5xKUHDh13tVGZ7tydt3ZeAru")
            );
            assert_eq!(SOLANA_CHAIN_ID, 34_268_394_551_451);
        }
    }

    /// Mainnet vectors from Circle's domain and native USDC registries.
    const CCTP_CORRIDORS: &[(u64, u32, &str)] = &[
        (1, 0, "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"),
        (43_114, 1, "b97ef9ef8734c71904d8002f8b6bc66dd9c48a6e"),
        (10, 2, "0b2c639c533813f4aa9d7837caf62653d097ff85"),
        (42_161, 3, "af88d065e77c8cc2239327c5edb3a432268e5831"),
        (8_453, 6, "833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
        (137, 7, "3c499c542cef5e3811e1192ce70d8cc03d5c3359"),
        (130, 10, "078d782b760474a361dda0af3839290b0ef57ad6"),
        (59_144, 11, "176211869ca2b568f2a7d4ee941e073a821ee1ff"),
        (146, 13, "29219dd400f2bf60e5a23d13be72b486d4038894"),
        (480, 14, "79a02482a880bce3f13e09da970dc34db4cd24d1"),
        (999, 19, "b88339cb7199b77e23db6e890353e22632ba630f"),
        (57_073, 21, "2d270e6886d130d724215a266106e6832161eaed"),
    ];

    #[test]
    fn cctp_domain_table_round_trips() {
        for &(chain, domain, address) in CCTP_CORRIDORS {
            let mut padded = [0; 32];
            hex::decode_to_slice(address, &mut padded[12..]).unwrap();
            assert_eq!(cctp_destination(chain), Some((domain, padded)));
            assert_eq!(cctp_domain_for_chain(chain), Some(domain));
            assert_eq!(chain_id_for_cctp_domain(domain), Some(chain));
        }
    }

    /// The matches are only an exact inverse if both columns are unique.
    #[test]
    fn cctp_domain_table_columns_are_unique() {
        for (i, &(chain, domain, _)) in CCTP_CORRIDORS.iter().enumerate() {
            for &(other_chain, other_domain, _) in &CCTP_CORRIDORS[i + 1..] {
                assert_ne!(chain, other_chain);
                assert_ne!(domain, other_domain);
            }
        }
    }

    #[test]
    fn cctp_domain_rejects_unmapped_chains() {
        // BNB is the deliberate omission (CCTP v2 there is USYC-only).
        assert_eq!(cctp_domain_for_chain(56), None);
        assert_eq!(cctp_domain_for_chain(0), None);
        assert_eq!(cctp_domain_for_chain(SOLANA_CHAIN_ID), None);
        // Testnets are unsupported — the corridor is mainnet-only.
        assert_eq!(cctp_domain_for_chain(11_155_111), None); // Ethereum Sepolia
        assert_eq!(cctp_domain_for_chain(421_614), None); // Arbitrum Sepolia
    }

    #[test]
    fn solana_domain_never_maps_to_an_evm_chain() {
        assert_eq!(chain_id_for_cctp_domain(SOLANA_CCTP_DOMAIN), None);
    }
}
