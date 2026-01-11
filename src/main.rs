use std::collections::HashMap;

use arbitrage_detection::{finder::ArbitrageFinder, types::TokenId};

fn main() {
    let mut finder = ArbitrageFinder::new(vec![
        // TODO
    ]);
    
    // Step 1: Find candidates every 350ms
    let candidates = finder.find_candidate_paths(5, 5.0);
    
    // Step 2: Calculate optimal trade for best candidates
    let capital = HashMap::from([
        (TokenId::new([0; 32]), (1_000_000_000 * 100)), // 100 SUI in base units
    ]);
    
    for candidate in candidates.iter().take(5) { // Check top 5
        if let Some(trade) = finder.calculate_optimal_trade(candidate, &capital, 0.001) {
            if trade.net_profit_after_gas > 0.0 {
                println!("Profitable trade found: {:?}", trade);
            }
        }
    }
}