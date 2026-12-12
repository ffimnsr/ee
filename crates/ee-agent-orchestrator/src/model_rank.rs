//! Deterministic provider-side ranking for critic-capable model advertisement.
//!
//! ACP exposes model choices in advertisement order but carries no quality
//! rating. Providers therefore rank candidates with the catalog data they own:
//! active chat routes with tools and enough context/output first, then higher
//! output price as the only catalog-wide strength proxy. The host consumes the
//! order when resolving `auto`; an explicit `model:<id>` target bypasses it.

use crate::model::ModelLimits;
use crate::model_metadata::ModelCost;

/// Rank used for routes that cannot serve a read-only review reliably.
pub const UNSUITABLE_ADVERTISE_RANK: u64 = u64::MAX;

const PRICE_BAND: u64 = 1_000_000_000_000;
const REASONING_PENALTY: u64 = 1_000_000_000_000_000;
const CONTEXT_PENALTY: u64 = 100_000_000_000_000;
const MIN_CONTEXT: u64 = 32_768;
const MIN_OUTPUT: u64 = 8_192;
const PREFERRED_CONTEXT: u64 = 200_000;

/// Lower ranks are advertised first. The registry reserves rank `0` for the
/// active root model, so every suitable critic route ranks above it.
#[must_use]
pub fn critic_advertise_rank(
    active: bool,
    tools_supported: bool,
    reasoning_supported: bool,
    limits: Option<ModelLimits>,
    cost: Option<ModelCost>,
) -> u64 {
    let Some(limits) = limits else {
        return UNSUITABLE_ADVERTISE_RANK;
    };
    if !active || !tools_supported || limits.context < MIN_CONTEXT || limits.output < MIN_OUTPUT {
        return UNSUITABLE_ADVERTISE_RANK;
    }
    let reasoning_penalty = if reasoning_supported { 0 } else { REASONING_PENALTY };
    let context_penalty = if limits.context >= PREFERRED_CONTEXT { 0 } else { CONTEXT_PENALTY };
    let output = cost.map_or(0, |cost| cost.output_micros).min(PRICE_BAND);
    reasoning_penalty + context_penalty + (PRICE_BAND - output) + 1
}

#[cfg(test)]
mod tests {
    use super::{UNSUITABLE_ADVERTISE_RANK, critic_advertise_rank};
    use crate::model::ModelLimits;
    use crate::model_metadata::ModelCost;

    fn cost(output_micros: u64) -> Option<ModelCost> {
        Some(ModelCost {
            input_micros: output_micros / 4,
            output_micros,
            cache_read_micros: None,
            cache_write_micros: None,
            tiers: &[],
        })
    }

    fn limits(context: u64, output: u64) -> Option<ModelLimits> {
        Some(ModelLimits::new(context, output))
    }

    #[test]
    fn stronger_priced_reasoning_route_ranks_first() {
        let strong =
            critic_advertise_rank(true, true, true, limits(1_000_000, 128_000), cost(15_000_000));
        let cheap =
            critic_advertise_rank(true, true, true, limits(1_000_000, 128_000), cost(500_000));
        assert!(strong < cheap, "strong={strong} cheap={cheap}");
    }

    #[test]
    fn reasoning_and_preferred_context_outrank_non_reasoning() {
        let reasoning =
            critic_advertise_rank(true, true, true, limits(1_000_000, 128_000), cost(100));
        let non_reasoning =
            critic_advertise_rank(true, true, false, limits(1_000_000, 128_000), cost(100));
        let small_context =
            critic_advertise_rank(true, true, true, limits(32_768, 128_000), cost(100));
        assert!(reasoning < small_context);
        assert!(reasoning < non_reasoning);
    }

    #[test]
    fn unsuitable_routes_sort_last() {
        assert_eq!(
            critic_advertise_rank(false, true, true, limits(1_000_000, 128_000), cost(1)),
            UNSUITABLE_ADVERTISE_RANK
        );
        assert_eq!(
            critic_advertise_rank(true, false, true, limits(1_000_000, 128_000), cost(1)),
            UNSUITABLE_ADVERTISE_RANK
        );
        assert_eq!(
            critic_advertise_rank(true, true, true, limits(8_192, 128_000), cost(1)),
            UNSUITABLE_ADVERTISE_RANK
        );
        assert_eq!(
            critic_advertise_rank(true, true, true, limits(1_000_000, 4_096), cost(1)),
            UNSUITABLE_ADVERTISE_RANK
        );
        assert_eq!(
            critic_advertise_rank(true, true, true, None, cost(1)),
            UNSUITABLE_ADVERTISE_RANK
        );
    }
}
