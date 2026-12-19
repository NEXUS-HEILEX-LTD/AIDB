//! Storage tier definitions

use serde::{Deserialize, Serialize};

/// Storage tier for blob placement
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StorageTier {
    /// Hot tier - fastest access, highest cost (NVMe/SSD)
    Hot,
    /// Warm tier - balanced (HDD/network)
    Warm,
    /// Cold tier - slowest access, lowest cost (object storage)
    Cold,
}

impl StorageTier {
    /// Get the next warmer tier
    pub fn promote(&self) -> Option<StorageTier> {
        match self {
            StorageTier::Cold => Some(StorageTier::Warm),
            StorageTier::Warm => Some(StorageTier::Hot),
            StorageTier::Hot => None,
        }
    }

    /// Get the next colder tier
    pub fn demote(&self) -> Option<StorageTier> {
        match self {
            StorageTier::Hot => Some(StorageTier::Warm),
            StorageTier::Warm => Some(StorageTier::Cold),
            StorageTier::Cold => None,
        }
    }

    /// Get relative cost factor (for placement decisions)
    pub fn cost_factor(&self) -> f64 {
        match self {
            StorageTier::Hot => 10.0,
            StorageTier::Warm => 3.0,
            StorageTier::Cold => 1.0,
        }
    }

    /// Get relative latency factor (for access predictions)
    pub fn latency_factor(&self) -> f64 {
        match self {
            StorageTier::Hot => 1.0,
            StorageTier::Warm => 10.0,
            StorageTier::Cold => 100.0,
        }
    }
}

/// Blob metadata for tier management
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobMeta {
    /// Blob ID
    pub id: uuid::Uuid,
    /// Current storage tier
    pub tier: StorageTier,
    /// Size in bytes
    pub size: u64,
    /// Content hash (BLAKE3)
    pub hash: [u8; 32],
    /// MIME type
    pub mime_type: String,
    /// Creation timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Last access timestamp
    pub last_accessed_at: chrono::DateTime<chrono::Utc>,
    /// Access count
    pub access_count: u64,
}

impl BlobMeta {
    pub fn new(
        id: uuid::Uuid,
        tier: StorageTier,
        size: u64,
        hash: [u8; 32],
        mime_type: impl Into<String>,
    ) -> Self {
        let now = chrono::Utc::now();
        Self {
            id,
            tier,
            size,
            hash,
            mime_type: mime_type.into(),
            created_at: now,
            last_accessed_at: now,
            access_count: 0,
        }
    }

    /// Record an access
    pub fn record_access(&mut self) {
        self.last_accessed_at = chrono::Utc::now();
        self.access_count += 1;
    }

    /// Calculate age since last access
    pub fn age_since_access(&self) -> chrono::Duration {
        chrono::Utc::now() - self.last_accessed_at
    }

    /// Calculate "heat" score for tier placement
    pub fn heat_score(&self) -> f64 {
        // Higher score = hotter (more recently/frequently accessed)
        let age_hours = self.age_since_access().num_hours().max(1) as f64;
        let recency = 1.0 / age_hours;
        let frequency = (self.access_count as f64).log2().max(1.0);
        recency * frequency
    }

    /// Should this blob be promoted to a hotter tier?
    pub fn should_promote(&self, threshold: f64) -> bool {
        self.tier.promote().is_some() && self.heat_score() > threshold
    }

    /// Should this blob be demoted to a colder tier?
    pub fn should_demote(&self, threshold: f64) -> bool {
        self.tier.demote().is_some() && self.heat_score() < threshold
    }
}

/// Tier placement policy
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierPolicy {
    /// Heat threshold for promotion
    pub promote_threshold: f64,
    /// Heat threshold for demotion
    pub demote_threshold: f64,
    /// Minimum age before demotion (hours)
    pub min_age_for_demotion: i64,
    /// Maximum size for hot tier (bytes per blob)
    pub hot_max_size: u64,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            promote_threshold: 10.0,
            demote_threshold: 0.1,
            min_age_for_demotion: 24,
            hot_max_size: 100 * 1024 * 1024, // 100MB
        }
    }
}

impl TierPolicy {
    /// Determine the best initial tier for a new blob
    pub fn initial_tier(&self, size: u64) -> StorageTier {
        if size <= self.hot_max_size {
            StorageTier::Hot
        } else {
            StorageTier::Warm
        }
    }

    /// Determine if a blob should change tiers
    pub fn evaluate(&self, meta: &BlobMeta) -> Option<StorageTier> {
        if meta.should_promote(self.promote_threshold) {
            // Check size constraint for hot tier
            if meta.tier == StorageTier::Warm && meta.size > self.hot_max_size {
                return None; // Too large for hot tier
            }
            return meta.tier.promote();
        }

        if meta.should_demote(self.demote_threshold) {
            // Check minimum age
            if meta.age_since_access().num_hours() >= self.min_age_for_demotion {
                return meta.tier.demote();
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tier_ordering() {
        assert_eq!(StorageTier::Hot.demote(), Some(StorageTier::Warm));
        assert_eq!(StorageTier::Warm.demote(), Some(StorageTier::Cold));
        assert_eq!(StorageTier::Cold.demote(), None);

        assert_eq!(StorageTier::Cold.promote(), Some(StorageTier::Warm));
        assert_eq!(StorageTier::Warm.promote(), Some(StorageTier::Hot));
        assert_eq!(StorageTier::Hot.promote(), None);
    }

    #[test]
    fn test_blob_meta_heat() {
        let mut meta = BlobMeta::new(
            uuid::Uuid::new_v4(),
            StorageTier::Hot,
            1024,
            [0u8; 32],
            "text/plain",
        );

        // Access multiple times
        for _ in 0..10 {
            meta.record_access();
        }

        assert!(meta.heat_score() > 0.0);
    }

    #[test]
    fn test_tier_policy() {
        let policy = TierPolicy::default();

        // Small blob should start in hot tier
        assert_eq!(policy.initial_tier(1024), StorageTier::Hot);

        // Large blob should start in warm tier
        assert_eq!(policy.initial_tier(200 * 1024 * 1024), StorageTier::Warm);
    }
}
