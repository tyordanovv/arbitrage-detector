#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct TokenId([u8; 32]);

impl TokenId {
    pub fn new(bytes: [u8; 32]) -> Self {
        TokenId(bytes)
    }
    
    pub fn from_sui_address(addr: &str) -> Option<Self> {
        let bytes = hex::decode(addr.trim_start_matches("0x")).ok()?;
        if bytes.len() == 32 {
            let mut array = [0u8; 32];
            array.copy_from_slice(&bytes);
            Some(TokenId(array))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct PoolEdge {
    pub token_a: TokenId,
    pub token_b: TokenId,
    pub reserve_a: u128,
    pub reserve_b: u128,
    pub fee_bps: u16,
    pub pool_id: [u8; 32],
    pub pool_type: PoolType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolType {
    ConstantProduct, // x*y=k
    Stable,          // Curve-like
    Concentrated,    // Uniswap V3 style
}

#[derive(Debug, Clone)]
pub struct ArbitragePath {
    pub tokens: Vec<TokenId>,
    pub edges: Vec<usize>,
    pub estimated_profit_bps: f64,
}


#[derive(Debug, Clone)]
pub struct OptimizedTrade {
    pub path: Vec<TokenId>,
    pub trade_amount: u128,
    pub expected_profit: f64,
    pub gas_estimate: u64,
    pub steps: Vec<PoolEdge>,
    pub net_profit_after_gas: f64,
}