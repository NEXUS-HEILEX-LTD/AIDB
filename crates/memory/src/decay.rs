//! Memory decay engine - human-like forgetting
//!
//! Implements decay scoring based on:
//! - Time since last access
//! - Access frequency
//! - Entity type half-life

use aidb_core::CompressionTier;
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Entity type half-lives in days
#[derive(Debug, Clone)]
pub struct DecayConfig {
    pub half_lives: HashMap<String, f32>,
    pub default_half_life: f32,
    pub warm_threshold: f32,
    pub cold_threshold: f32,
}

impl Default for DecayConfig {
    fn default() -> Self {
        let mut half_lives = HashMap::new();
        half_lives.insert("Rule".to_string(), 90.0);
        half_lives.insert("Decision".to_string(), 45.0);
        half_lives.insert("Person".to_string(), f32::MAX); // Never decay
        half_lives.insert("Project".to_string(), 45.0);
        half_lives.insert("Lesson".to_string(), 30.0);
        half_lives.insert("Session".to_string(), 7.0);
        half_lives.insert("Cache".to_string(), 1.0);

        Self {
            half_lives,
            default_half_life: 30.0,
            warm_threshold: 0.7,
            cold_threshold: 0.3,
        }
    }
}

/// Calculate decay score for a memory
///
/// The score halves every *effective half-life* since the last access, where the effective
/// half-life is the entity type's half-life stretched by use:
///
/// ```text
/// score = 0.5 ^ (days_since_access / (half_life × (1 + ln(1 + access_count))))
/// ```
///
/// A memory just read scores 1.0 (Hot) however often it was read before; frequent use only
/// slows its decay. (The previous formula multiplied by a usage factor, so a memory read
/// once scored 0.65 and fell to Warm right after the read.)
pub fn calculate_decay_score(
    entity_type: &str,
    last_accessed: DateTime<Utc>,
    access_count: u64,
    config: &DecayConfig,
) -> f32 {
    let now = Utc::now();
    let days_since_access = (now - last_accessed).num_hours() as f32 / 24.0;

    // Get half-life for entity type
    let half_life = config
        .half_lives
        .get(entity_type)
        .copied()
        .unwrap_or(config.default_half_life);

    // Person type never decays
    if half_life == f32::MAX {
        return 1.0;
    }

    // Frequent use stretches the half-life logarithmically (1 read: x1.7, 9 reads: x3.3)
    let effective_half_life = half_life * (1.0 + (access_count as f32 + 1.0).ln());
    let score = 0.5_f32.powf(days_since_access.max(0.0) / effective_half_life);

    score.clamp(0.0, 1.0)
}

/// Determine which compression tier a memory should be in based on decay score
pub fn determine_tier(decay_score: f32, config: &DecayConfig) -> CompressionTier {
    if decay_score >= config.warm_threshold {
        CompressionTier::Hot
    } else if decay_score >= config.cold_threshold {
        CompressionTier::Warm
    } else {
        CompressionTier::Cold
    }
}

/// Check if memory should be flagged for summarization
pub fn should_flag_for_summarization(
    decay_score: f32,
    current_tier: CompressionTier,
    config: &DecayConfig,
) -> bool {
    let target_tier = determine_tier(decay_score, config);

    // Only flag if transitioning from Hot to Warm
    current_tier == CompressionTier::Hot && target_tier == CompressionTier::Warm
}

/// Check if memory should be archived
pub fn should_archive(
    decay_score: f32,
    current_tier: CompressionTier,
    config: &DecayConfig,
) -> bool {
    let target_tier = determine_tier(decay_score, config);

    // Archive if transitioning to Cold from any tier
    target_tier == CompressionTier::Cold && current_tier != CompressionTier::Cold
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn test_decay_config_default() {
        let config = DecayConfig::default();

        assert_eq!(config.half_lives.get("Rule"), Some(&90.0));
        assert_eq!(config.half_lives.get("Decision"), Some(&45.0));
        assert_eq!(config.half_lives.get("Session"), Some(&7.0));
        assert_eq!(config.default_half_life, 30.0);
    }

    #[test]
    fn test_fresh_memory_score() {
        let config = DecayConfig::default();
        let now = Utc::now();

        let score = calculate_decay_score("Rule", now, 0, &config);

        // Fresh memory should have high score (close to 1.0)
        assert!(score > 0.4, "Fresh memory score {} should be > 0.4", score);
    }

    #[test]
    fn test_old_memory_decays() {
        let config = DecayConfig::default();
        let old_time = Utc::now() - Duration::days(90); // One half-life for Rule

        let score = calculate_decay_score("Rule", old_time, 0, &config);

        // After one half-life without reads, the score is half
        assert!(
            (score - 0.5).abs() < 0.01,
            "Old memory score {} should be 0.5",
            score
        );
    }

    #[test]
    fn test_frequently_accessed_decays_slower() {
        let config = DecayConfig::default();
        let old_time = Utc::now() - Duration::days(30);

        let score_low_access = calculate_decay_score("Rule", old_time, 1, &config);
        let score_high_access = calculate_decay_score("Rule", old_time, 100, &config);

        // More access should mean higher score
        assert!(
            score_high_access > score_low_access,
            "High access score {} should be > low access score {}",
            score_high_access,
            score_low_access
        );
    }

    #[test]
    fn test_a_read_keeps_a_memory_hot() {
        let config = DecayConfig::default();
        let now = Utc::now();
        // Just read, once or many times: Hot, not Warm
        for reads in [0, 1, 2, 50] {
            let score = calculate_decay_score("Lesson", now, reads, &config);
            assert_eq!(score, 1.0, "{} reads", reads);
            assert_eq!(determine_tier(score, &config), CompressionTier::Hot);
        }
    }

    #[test]
    fn test_tiers_follow_age_and_use() {
        let config = DecayConfig::default();
        let tier = |days: i64, reads: u64| {
            let last = Utc::now() - Duration::days(days);
            determine_tier(calculate_decay_score("Note", last, reads, &config), &config)
        };
        // Default half-life 30 days, never read
        assert_eq!(tier(10, 0), CompressionTier::Hot);
        assert_eq!(tier(20, 0), CompressionTier::Warm);
        assert_eq!(tier(60, 0), CompressionTier::Cold);
        // Read often, the same age stays hotter
        assert_eq!(tier(20, 9), CompressionTier::Hot);
        assert_eq!(tier(60, 9), CompressionTier::Warm);
    }

    #[test]
    fn test_person_never_decays() {
        let config = DecayConfig::default();
        let very_old = Utc::now() - Duration::days(365);

        let score = calculate_decay_score("Person", very_old, 0, &config);

        // Person type should never decay
        assert_eq!(score, 1.0, "Person score should be 1.0, got {}", score);
    }

    #[test]
    fn test_session_decays_fast() {
        let config = DecayConfig::default();
        let week_ago = Utc::now() - Duration::days(7); // One half-life for Session

        let rule_score = calculate_decay_score("Rule", week_ago, 0, &config);
        let session_score = calculate_decay_score("Session", week_ago, 0, &config);

        // Session should decay faster than Rule
        assert!(
            session_score < rule_score,
            "Session score {} should be < Rule score {}",
            session_score,
            rule_score
        );
    }

    #[test]
    fn test_determine_tier_hot() {
        let config = DecayConfig::default();

        let tier = determine_tier(0.8, &config);
        assert_eq!(tier, CompressionTier::Hot);
    }

    #[test]
    fn test_determine_tier_warm() {
        let config = DecayConfig::default();

        let tier = determine_tier(0.5, &config);
        assert_eq!(tier, CompressionTier::Warm);
    }

    #[test]
    fn test_determine_tier_cold() {
        let config = DecayConfig::default();

        let tier = determine_tier(0.2, &config);
        assert_eq!(tier, CompressionTier::Cold);
    }

    #[test]
    fn test_refresh_on_access() {
        let config = DecayConfig::default();
        let old_time = Utc::now() - Duration::days(30);

        // Before access
        let old_score = calculate_decay_score("Rule", old_time, 5, &config);

        // After access (simulated by using now as last_accessed)
        let new_score = calculate_decay_score("Rule", Utc::now(), 6, &config);

        // Score should be higher after access
        assert!(
            new_score > old_score,
            "Score after access {} should be > before {}",
            new_score,
            old_score
        );
    }

    #[test]
    fn test_should_flag_for_summarization() {
        let config = DecayConfig::default();

        // Hot tier doesn't need summarization yet
        assert!(!should_flag_for_summarization(
            0.8,
            CompressionTier::Hot,
            &config
        ));

        // Dropping to warm tier needs summarization
        assert!(should_flag_for_summarization(
            0.5,
            CompressionTier::Hot,
            &config
        ));

        // Already warm, no need to flag again
        assert!(!should_flag_for_summarization(
            0.5,
            CompressionTier::Warm,
            &config
        ));
    }

    #[test]
    fn test_should_archive() {
        let config = DecayConfig::default();

        // Hot to Cold should archive
        assert!(should_archive(0.2, CompressionTier::Hot, &config));

        // Warm to Cold should archive
        assert!(should_archive(0.2, CompressionTier::Warm, &config));

        // Already Cold, no need to archive again
        assert!(!should_archive(0.2, CompressionTier::Cold, &config));

        // High score, shouldn't archive
        assert!(!should_archive(0.8, CompressionTier::Hot, &config));
    }
}
