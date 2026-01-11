use std::{cmp::Ordering, collections::HashMap, time::{Duration, Instant}};

use rustc_hash::FxHashMap;

use crate::types::{ArbitragePath, OptimizedTrade, PoolEdge, PoolType, TokenId};

pub struct ArbitrageFinder {
    // Graph representation
    graph: FxHashMap<TokenId, Vec<(TokenId, usize)>>, // (neighbor, edge_idx)
    edges: Vec<PoolEdge>,
    edge_index_map: FxHashMap<[u8; 32], usize>, // pool_id -> edge_idx
    
    // Cache for performance
    log_price_cache: FxHashMap<(TokenId, TokenId), f64>,
    last_cache_invalidation: Instant,
}

impl ArbitrageFinder {
    // ========== GRAPH BUILDING ==========
    
    pub fn new(edges: Vec<PoolEdge>) -> Self {
        let mut graph = FxHashMap::default();
        let mut edge_index_map = FxHashMap::default();
        
        for (idx, edge) in edges.iter().enumerate() {
            // Add forward direction
            graph.entry(edge.token_a)
                .or_insert_with(Vec::new)
                .push((edge.token_b, idx));
            
            // Add reverse direction (bidirectional graph)
            graph.entry(edge.token_b)
                .or_insert_with(Vec::new)
                .push((edge.token_a, idx));
            
            edge_index_map.insert(edge.pool_id, idx);
        }
        
        Self {
            graph,
            edges,
            edge_index_map,
            log_price_cache: FxHashMap::default(),
            last_cache_invalidation: Instant::now(),
        }
    }
    
    /// Step 1: Build adjacency matrix with negative log prices
    pub fn build_log_price_matrix(&mut self) -> FxHashMap<TokenId, FxHashMap<TokenId, f64>> {
        let mut matrix = FxHashMap::default();
        
        for token in self.graph.keys() {
            let mut row = FxHashMap::default();
            
            // Direct edges
            if let Some(neighbors) = self.graph.get(token) {
                for &(neighbor, edge_idx) in neighbors {
                    let edge = &self.edges[edge_idx];
                    let price = self.edge_weight_no_fee(edge);
                    row.insert(neighbor, price);
                }
            }
            
            matrix.insert(*token, row);
        }
        
        matrix
    }
    
    /// Weight as negative log price (no fees)
    pub fn edge_weight_no_fee(&self, edge: &PoolEdge) -> f64 {
        // Convert to log(price) with price = reserve_b / reserve_a
        // Negative because we're looking for negative cycles
        if edge.reserve_a == 0 || edge.reserve_b == 0 {
            return f64::INFINITY;
        }
        
        let price = edge.reserve_b as f64 / edge.reserve_a as f64;
        -price.ln()
    }
    
    /// Convert basis points to log space
    pub fn bps_to_log(&self, bps: f64) -> f64 {
        // Convert 0.05% (5 bps) to log multiplier
        // log(1 + bps/10000)
        (1.0 + bps / 10000.0).ln()
    }
    
    // ========== NEGATIVE CYCLE DETECTION ==========
    
    /// Limited Bellman-Ford with early exit
    pub fn bellman_ford_limited(
        &self,
        start: TokenId,
        max_hops: usize
    ) -> (FxHashMap<TokenId, f64>, FxHashMap<TokenId, (TokenId, usize)>) {
        let mut dist = FxHashMap::default();
        let mut predecessor = FxHashMap::default();
        
        dist.insert(start, 0.0);
        
        // Relax edges up to max_hops times
        for _ in 0..max_hops {
            let mut updated = false;
            
            for (edge_idx, edge) in self.edges.iter().enumerate() {
                // Try both directions
                if let Some(&dist_a) = dist.get(&edge.token_a) {
                    let new_dist = dist_a + self.edge_weight_no_fee(edge);
                    
                    match dist.get(&edge.token_b) {
                        Some(&current) if new_dist < current - 1e-12 => {
                            dist.insert(edge.token_b, new_dist);
                            predecessor.insert(edge.token_b, (edge.token_a, edge_idx));
                            updated = true;
                        }
                        None => {
                            dist.insert(edge.token_b, new_dist);
                            predecessor.insert(edge.token_b, (edge.token_a, edge_idx));
                            updated = true;
                        }
                        _ => {}
                    }
                }
                
                // Reverse direction
                if let Some(&dist_b) = dist.get(&edge.token_b) {
                    // For reverse: price = reserve_a / reserve_b
                    let reverse_price = edge.reserve_a as f64 / edge.reserve_b as f64;
                    let reverse_weight = -reverse_price.ln();
                    let new_dist = dist_b + reverse_weight;
                    
                    match dist.get(&edge.token_a) {
                        Some(&current) if new_dist < current - 1e-12 => {
                            dist.insert(edge.token_a, new_dist);
                            predecessor.insert(edge.token_a, (edge.token_b, edge_idx));
                            updated = true;
                        }
                        None => {
                            dist.insert(edge.token_a, new_dist);
                            predecessor.insert(edge.token_a, (edge.token_b, edge_idx));
                            updated = true;
                        }
                        _ => {}
                    }
                }
            }
            
            if !updated {
                break;
            }
        }
        
        (dist, predecessor)
    }
    
    /// Detect negative cycle from start token back to itself
    pub fn detect_negative_cycle(
        &self,
        start: TokenId,
        dist: &FxHashMap<TokenId, f64>,
        predecessor: &FxHashMap<TokenId, (TokenId, usize)>
    ) -> Option<f64> {
        // Try to find a path back to start
        let mut best_profit = f64::NEG_INFINITY;
        
        // Check all tokens that can reach start
        for (&token, &(pred_token, edge_idx)) in predecessor {
            if pred_token == start {
                // Check if token can go back to start
                if let Some(&start_dist) = dist.get(&token) {
                    // Get edge from token to start (if exists)
                    if let Some(return_edge_idx) = self.find_edge(token, start) {
                        let edge = &self.edges[return_edge_idx];
                        let return_weight = self.edge_weight_no_fee(edge);
                        let cycle_profit = -start_dist - return_weight; // Negative of total weight
                        
                        if cycle_profit > best_profit {
                            best_profit = cycle_profit;
                        }
                    }
                }
            }
        }
        
        if best_profit > 0.0 {
            Some(-best_profit) // Return negative weight
        } else {
            None
        }
    }
    
    /// Reconstruct path from predecessor map
    pub fn reconstruct_path(
        &self,
        start: TokenId,
        predecessor: &FxHashMap<TokenId, (TokenId, usize)>
    ) -> Option<(Vec<TokenId>, Vec<usize>)> {
        // Find a token that forms a cycle with start
        let mut cycle_token = None;
        
        for (&token, &(pred, _)) in predecessor {
            if pred == start {
                // Check if we can return to start
                if self.find_edge(token, start).is_some() {
                    cycle_token = Some(token);
                    break;
                }
            }
        }
        
        let cycle_token = cycle_token?;
        
        // Reconstruct the path
        let mut path_tokens = Vec::new();
        let mut path_edges = Vec::new();
        let mut current = cycle_token;
        
        // Backtrack from cycle_token to start
        while current != start {
            let (pred, edge_idx) = predecessor.get(&current)?;
            path_tokens.push(current);
            path_edges.push(*edge_idx);
            current = *pred;
        }
        
        // Add the final edge back to start
        if let Some(edge_idx) = self.find_edge(cycle_token, start) {
            path_edges.push(edge_idx);
            path_tokens.push(start);
            
            // Reverse to get correct order
            path_tokens.reverse();
            path_edges.reverse();
            
            Some((path_tokens, path_edges))
        } else {
            None
        }
    }
    
    /// Find edge between two tokens (directed)
    pub fn find_edge(&self, token_a: TokenId, token_b: TokenId) -> Option<usize> {
        self.graph.get(&token_a).and_then(|neighbors| {
            neighbors.iter()
                .find(|&&(t, _)| t == token_b)
                .map(|&(_, idx)| idx)
        })
    }
    
    // ========== STEP 2: DETAILED SIMULATION ==========
    
    /// Simulate constant product swap
    pub fn simulate_constant_product(&self, edge: &PoolEdge, amount_in: u128) -> u128 {
        if amount_in == 0 || edge.reserve_a == 0 || edge.reserve_b == 0 {
            return 0;
        }
        
        let fee_multiplier = (10000 - edge.fee_bps as u128) as f64 / 10000.0;
        let amount_in_with_fee = amount_in as f64 * fee_multiplier;
        
        // Constant product formula: (x + Δx)(y - Δy) = k
        // Δy = (y * Δx) / (x + Δx)
        let numerator = edge.reserve_b as f64 * amount_in_with_fee;
        let denominator = edge.reserve_a as f64 + amount_in_with_fee;
        
        (numerator / denominator) as u128
    }
    
    /// Simulate trade and return output amount
    pub fn simulate_trade(&self, edges: &[usize], amount_in: u128) -> u128 {
        let mut amount = amount_in;
        
        for &edge_idx in edges {
            let edge = &self.edges[edge_idx];
            
            // Determine direction
            let (reserve_in, reserve_out) = if amount == 0 {
                (0, 0)
            } else if self.is_direction_a_to_b(edge, amount) {
                (edge.reserve_a, edge.reserve_b)
            } else {
                (edge.reserve_b, edge.reserve_a)
            };
            
            amount = match edge.pool_type {
                PoolType::ConstantProduct => self.simulate_cp_swap(reserve_in, reserve_out, amount, edge.fee_bps),
                PoolType::Stable => self.simulate_stable_swap(reserve_in, reserve_out, amount, edge.fee_bps),
                PoolType::Concentrated => self.simulate_concentrated_swap(edge, amount),
            };
            
            if amount == 0 {
                break;
            }
        }
        
        amount
    }
    
    /// Wrapper for profit calculation
    pub fn simulate_trade_profit(&self, edges: &[usize], amount_in: u128) -> f64 {
        let output = self.simulate_trade(edges, amount_in);
        if amount_in == 0 {
            return 0.0;
        }
        output as f64 / amount_in as f64 - 1.0
    }
    
    // ========== POOL TYPE SPECIFIC SIMULATIONS ==========
    
    fn simulate_cp_swap(&self, reserve_in: u128, reserve_out: u128, amount_in: u128, fee_bps: u16) -> u128 {
        if reserve_in == 0 || reserve_out == 0 || amount_in == 0 {
            return 0;
        }
        
        let fee_multiplier = (10000 - fee_bps as u128) as f64 / 10000.0;
        let amount_in_with_fee = amount_in as f64 * fee_multiplier;
        
        let numerator = reserve_out as f64 * amount_in_with_fee;
        let denominator = reserve_in as f64 + amount_in_with_fee;
        
        (numerator / denominator) as u128
    }
    
    fn simulate_stable_swap(&self, reserve_in: u128, reserve_out: u128, amount_in: u128, fee_bps: u16) -> u128 {
        // Simplified stable swap approximation
        // In production, implement proper invariant calculation
        if reserve_in == 0 || reserve_out == 0 || amount_in == 0 {
            return 0;
        }
        
        let fee_multiplier = 1.0 - (fee_bps as f64 / 10000.0);
        let effective_amount = amount_in as f64 * fee_multiplier;
        
        // Assuming small price impact (stable pools)
        let price = reserve_out as f64 / reserve_in as f64;
        (effective_amount * price) as u128
    }
    
    fn simulate_concentrated_swap(&self, edge: &PoolEdge, amount_in: u128) -> u128 {
        // For PoC, treat as constant product with lower slippage
        // In production, implement tick math
        if edge.reserve_a == 0 || edge.reserve_b == 0 || amount_in == 0 {
            return 0;
        }
        
        // Check direction
        let (reserve_in, reserve_out) = if self.is_direction_a_to_b(edge, amount_in) {
            (edge.reserve_a, edge.reserve_b)
        } else {
            (edge.reserve_b, edge.reserve_a)
        };
        
        self.simulate_cp_swap(reserve_in, reserve_out, amount_in, edge.fee_bps)
    }
    
    fn is_direction_a_to_b(&self, edge: &PoolEdge, amount: u128) -> bool {
        // Simple heuristic: check which token we're trying to swap
        // In production, track direction explicitly
        // For now, assume we always swap token_a for token_b
        true
    }
    
    // ========== GAS ESTIMATION ==========
    
    /// Estimate Sui gas costs for executing the arbitrage
    pub fn estimate_gas(&self, edges: &[usize]) -> u64 {
        let mut total_gas = 5000;
        
        for &edge_idx in edges {
            let edge = &self.edges[edge_idx];
            
            // Gas depends on pool type and operations
            total_gas += match edge.pool_type {
                PoolType::ConstantProduct => {
                    // Simple swap: 2 coin transfers + math
                    3000
                }
                PoolType::Stable => {
                    // More complex math
                    5000
                }
                PoolType::Concentrated => {
                    // Tick calculations and sqrt operations
                    7000
                }
            };
            
            // Additional gas for each unique package/DEX
            // (Same DEX pools in same package cost less)
        }
        
        // Add buffer for safety
        total_gas * 12 / 10 // 20% buffer
    }
    
    // ========== MAIN PUBLIC INTERFACE ==========
    
    /// Find candidate arbitrage paths (Step 1)
    pub fn find_candidate_paths(
        &mut self,
        max_hops: usize,
        min_profit_bps: f64
    ) -> Vec<ArbitragePath> {
        let mut candidates = Vec::new();
        let min_profit_log = self.bps_to_log(min_profit_bps);
        
        // Clear cache if too old
        if self.last_cache_invalidation.elapsed() > Duration::from_secs(1) {
            self.log_price_cache.clear();
            self.last_cache_invalidation = Instant::now();
        }
        
        // For each token as potential start
        let tokens: Vec<TokenId> = self.graph.keys().copied().collect();
        
        for &start_token in &tokens {
            let (dist, predecessor) = self.bellman_ford_limited(start_token, max_hops);
            
            // Find cycles back to start
            if let Some((tokens, edges)) = self.reconstruct_path(start_token, &predecessor) {
                // Calculate profit in log space
                let mut total_log_weight = 0.0;
                for &edge_idx in &edges {
                    total_log_weight += self.edge_weight_no_fee(&self.edges[edge_idx]);
                }
                
                // Negative weight means profit
                let profit_log = -total_log_weight;
                
                if profit_log > min_profit_log {
                    candidates.push(ArbitragePath {
                        tokens,
                        edges,
                        estimated_profit_bps: profit_log.exp() - 1.0,
                    });
                }
            }
        }
        
        // Sort by estimated profit
        candidates.sort_by(|a, b| {
            b.estimated_profit_bps.partial_cmp(&a.estimated_profit_bps)
                .unwrap_or(Ordering::Equal)
        });
        
        candidates
    }
    
    /// Calculate optimal trade (Step 2)
    pub fn calculate_optimal_trade(
        &self,
        candidate: &ArbitragePath,
        capital_available: &HashMap<TokenId, u128>,
        gas_price: f64,
    ) -> Option<OptimizedTrade> {
        let start_token = *candidate.tokens.first()?;
        let max_capital = capital_available.get(&start_token).copied().unwrap_or(0);
        
        if max_capital == 0 {
            return None;
        }
        
        // Golden-section search for optimal input amount
        let optimal_amount = self.golden_section_search(
            &candidate.edges,
            max_capital,
            10 // iterations
        )?;
        
        // Simulate exact trade
        let output_amount = self.simulate_trade(&candidate.edges, optimal_amount);
        
        if output_amount <= optimal_amount {
            return None; // No profit
        }
        
        let expected_profit = (output_amount as f64 / optimal_amount as f64) - 1.0;
        let gas_estimate = self.estimate_gas(&candidate.edges);
        let gas_cost = gas_estimate as f64 * gas_price;
        let net_profit = (output_amount as f64 - optimal_amount as f64) - gas_cost;
        
        Some(OptimizedTrade {
            path: candidate.tokens.clone(),
            trade_amount: optimal_amount,
            expected_profit,
            gas_estimate,
            steps: candidate.edges.iter().map(|&idx| self.edges[idx].clone()).collect(),
            net_profit_after_gas: net_profit,
        })
    }
    
    // ========== OPTIMIZATION ALGORITHMS ==========
    
    /// Golden-section search for optimal trade amount
    fn golden_section_search(
        &self,
        edges: &[usize],
        max_capital: u128,
        iterations: usize
    ) -> Option<u128> {
        let phi = 0.618; // Golden ratio
        let mut a = 0.0;
        let mut b = max_capital as f64;
        
        let mut x1 = b - phi * (b - a);
        let mut x2 = a + phi * (b - a);
        
        for _ in 0..iterations {
            let f1 = -self.simulate_trade_profit(edges, x1 as u128);
            let f2 = -self.simulate_trade_profit(edges, x2 as u128);
            
            if f1 < f2 {
                b = x2;
                x2 = x1;
                x1 = b - phi * (b - a);
            } else {
                a = x1;
                x1 = x2;
                x2 = a + phi * (b - a);
            }
        }
        
        let optimal = ((a + b) / 2.0) as u128;
        
        // Ensure minimum trade size
        if optimal < 1000 { // Minimum 1000 base units
            return None;
        }
        
        Some(optimal)
    }
    
    // ========== UPDATE METHODS ==========
    
    /// Update a single pool
    pub fn update_pool(&mut self, pool_id: [u8; 32], new_edge: PoolEdge) -> bool {
        if let Some(&idx) = self.edge_index_map.get(&pool_id) {
            // Remove old cache entries
            let old_edge = &self.edges[idx];
            self.log_price_cache.remove(&(old_edge.token_a, old_edge.token_b));
            self.log_price_cache.remove(&(old_edge.token_b, old_edge.token_a));
            
            // Update edge
            self.edges[idx] = new_edge;
            true
        } else {
            false
        }
    }
    
    /// Batch update pools
    pub fn update_pools(&mut self, updates: Vec<(PoolEdge)>) {
        for edge in updates {
            self.update_pool(edge.pool_id, edge);
        }
    }
}