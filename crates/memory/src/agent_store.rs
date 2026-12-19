//! Persistent storage for Agent entities
//!
//! Agents live in the agents column family. An index in the indexes column family maps each
//! agent's token hash to its id, so authenticating a request is a point lookup rather than a
//! scan of every agent.
//!
//! All writes go through one lock. Token credentials change only through
//! [`AgentStore::rotate_token`] and [`AgentStore::set_token_expiry`] (or a full
//! [`AgentStore::put`]): [`AgentStore::update`] keeps the stored token, so a profile update
//! based on a record read before a rotation can never bring the revoked token back, and an
//! update racing a delete cannot resurrect the agent.

use aidb_core::{Agent, AgentId, AgentStatus};
use aidb_storage::{cf, BatchOp, KvStore};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use crate::error::MemoryResult;
use crate::MemoryError;

/// Stored agent record with all fields for serialization
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredAgent {
    pub id: String,
    pub name: String,
    pub org_id: String,
    pub team_id: String,
    pub private_scope_id: String,
    pub status: String,
    pub capabilities: Vec<String>,
    pub token_hash: String,
    pub created_at: String,
    pub last_active_at: String,
    /// When the agent's current token stops working (RFC 3339); None: it does not expire
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<String>,
}

impl StoredAgent {
    /// Whether the agent's token has an expiry that has passed
    ///
    /// An expiry that cannot be parsed counts as passed: a damaged record fails closed.
    pub fn token_expired(&self) -> bool {
        match &self.token_expires_at {
            None => false,
            Some(ts) => chrono::DateTime::parse_from_rfc3339(ts)
                .map(|t| t.with_timezone(&chrono::Utc) <= chrono::Utc::now())
                .unwrap_or(true),
        }
    }
}

impl From<&Agent> for StoredAgent {
    fn from(agent: &Agent) -> Self {
        Self {
            id: agent.id.to_string(),
            name: agent.name.clone(),
            org_id: agent.org_id.0.to_string(),
            team_id: agent.team_id.0.to_string(),
            private_scope_id: agent.private_scope_id.0.to_string(),
            status: match agent.status {
                AgentStatus::Active => "active".to_string(),
                AgentStatus::Suspended => "suspended".to_string(),
                AgentStatus::Archived => "archived".to_string(),
            },
            // Not part of `Agent`: the caller sets the capabilities and the token
            capabilities: Vec::new(),
            token_hash: String::new(),
            created_at: agent.created_at.to_rfc3339(),
            last_active_at: agent.last_active_at.to_rfc3339(),
            token_expires_at: None,
        }
    }
}

/// Key prefix of the token-hash -> agent-id index in the indexes column family
const TOKEN_INDEX_PREFIX: &str = "agent_token:";

fn token_index_key(token_hash: &str) -> Vec<u8> {
    format!("{}{}", TOKEN_INDEX_PREFIX, token_hash).into_bytes()
}

fn decode(bytes: &[u8]) -> MemoryResult<StoredAgent> {
    serde_json::from_slice(bytes)
        .map_err(|e| MemoryError::Internal(format!("Failed to deserialize agent: {}", e)))
}

fn not_found(id: &str) -> MemoryError {
    match id.parse::<uuid::Uuid>() {
        Ok(uuid) => MemoryError::not_found(uuid),
        Err(_) => MemoryError::Internal(format!("Agent {} no longer exists", id)),
    }
}

/// Persistent storage for agents
pub struct AgentStore {
    kv: Arc<KvStore>,
    /// Serializes every write, so read-modify-write sequences cannot interleave
    write_lock: Mutex<()>,
}

impl AgentStore {
    /// Create a new agent store backed by the given KvStore
    ///
    /// Call [`Self::rebuild_token_index`] once at startup: agents written before the token
    /// index existed cannot sign in until it has run.
    pub fn new(kv: Arc<KvStore>) -> Self {
        Self {
            kv,
            write_lock: Mutex::new(()),
        }
    }

    fn put_agent_op(stored: &StoredAgent) -> MemoryResult<BatchOp> {
        let value = serde_json::to_vec(stored)
            .map_err(|e| MemoryError::Internal(format!("Failed to serialize agent: {}", e)))?;
        Ok(BatchOp::put(
            cf::AGENTS,
            stored.id.clone().into_bytes(),
            value,
        ))
    }

    /// Write `stored` as it is, replacing any record with its id, and keep the token index
    /// in step (the replaced record's token stops working). The caller holds the write lock.
    fn replace_locked(&self, stored: &StoredAgent) -> MemoryResult<()> {
        let mut ops = Vec::new();
        if let Some(existing) = self.get_by_key(&stored.id)? {
            if !existing.token_hash.is_empty() && existing.token_hash != stored.token_hash {
                ops.push(BatchOp::delete(
                    cf::INDEXES,
                    token_index_key(&existing.token_hash),
                ));
            }
        }
        if !stored.token_hash.is_empty() {
            ops.push(BatchOp::put(
                cf::INDEXES,
                token_index_key(&stored.token_hash),
                stored.id.clone().into_bytes(),
            ));
        }
        ops.push(Self::put_agent_op(stored)?);
        self.kv.batch_write(ops)?;
        Ok(())
    }

    /// Store an agent with its token hash and capabilities (insert or replace)
    pub fn store(
        &self,
        agent: &Agent,
        token_hash: &str,
        capabilities: &[String],
    ) -> MemoryResult<()> {
        let mut stored = StoredAgent::from(agent);
        stored.token_hash = token_hash.to_string();
        stored.capabilities = capabilities.to_vec();
        self.put(&stored)
    }

    /// Store an agent record as it is, token included (insert or replace)
    pub fn put(&self, stored: &StoredAgent) -> MemoryResult<()> {
        let _guard = self.write_lock.lock();
        self.replace_locked(stored)
    }

    /// Get an agent by ID
    pub fn get(&self, id: &AgentId) -> MemoryResult<Option<StoredAgent>> {
        self.get_by_key(&id.to_string())
    }

    fn get_by_key(&self, key: &str) -> MemoryResult<Option<StoredAgent>> {
        match self.kv.get(cf::AGENTS, key.as_bytes())? {
            Some(bytes) => Ok(Some(decode(&bytes)?)),
            None => Ok(None),
        }
    }

    /// List all agents
    pub fn list(&self) -> MemoryResult<Vec<StoredAgent>> {
        self.kv
            .scan_prefix(cf::AGENTS, b"")?
            .into_iter()
            .map(|(_key, value)| decode(&value))
            .collect()
    }

    /// Delete an agent by ID; its token stops working in the same write
    pub fn delete(&self, id: &AgentId) -> MemoryResult<()> {
        let _guard = self.write_lock.lock();
        let key = id.to_string();
        let mut ops = vec![BatchOp::delete(cf::AGENTS, key.clone().into_bytes())];
        if let Some(existing) = self.get_by_key(&key)? {
            if !existing.token_hash.is_empty() {
                ops.push(BatchOp::delete(
                    cf::INDEXES,
                    token_index_key(&existing.token_hash),
                ));
            }
        }
        self.kv.batch_write(ops)?;
        Ok(())
    }

    /// Update an agent's profile: name, status, capabilities, scopes, timestamps
    ///
    /// The token hash and expiry stay as they are in the store, whatever `stored` holds:
    /// change them with [`Self::rotate_token`] or [`Self::set_token_expiry`]. Fails with
    /// NotFound if the agent no longer exists, rather than writing it back.
    pub fn update(&self, stored: &StoredAgent) -> MemoryResult<()> {
        let _guard = self.write_lock.lock();
        let current = self
            .get_by_key(&stored.id)?
            .ok_or_else(|| not_found(&stored.id))?;

        let mut merged = stored.clone();
        merged.token_hash = current.token_hash;
        merged.token_expires_at = current.token_expires_at;
        self.kv.batch_write(vec![Self::put_agent_op(&merged)?])?;
        Ok(())
    }

    /// Replace an agent's token
    ///
    /// The old token stops working in the same atomic write that enables the new one.
    /// Returns the updated record, or None if the agent does not exist.
    pub fn rotate_token(
        &self,
        id: &AgentId,
        new_token_hash: &str,
        expires_at: Option<String>,
    ) -> MemoryResult<Option<StoredAgent>> {
        let _guard = self.write_lock.lock();
        let Some(mut agent) = self.get(id)? else {
            return Ok(None);
        };
        agent.token_hash = new_token_hash.to_string();
        agent.token_expires_at = expires_at;
        self.replace_locked(&agent)?;
        Ok(Some(agent))
    }

    /// Change when an agent's current token expires (None: never)
    ///
    /// Returns the updated record, or None if the agent does not exist.
    pub fn set_token_expiry(
        &self,
        id: &AgentId,
        expires_at: Option<String>,
    ) -> MemoryResult<Option<StoredAgent>> {
        let _guard = self.write_lock.lock();
        let Some(mut agent) = self.get(id)? else {
            return Ok(None);
        };
        agent.token_expires_at = expires_at;
        self.kv.batch_write(vec![Self::put_agent_op(&agent)?])?;
        Ok(Some(agent))
    }

    /// Make the token index match the agent records
    ///
    /// Adds the entries of agents stored before the index existed and drops entries that no
    /// longer match an agent's token. Run once at startup. Returns the number of agents
    /// indexed.
    pub fn rebuild_token_index(&self) -> MemoryResult<usize> {
        let _guard = self.write_lock.lock();
        let wanted: HashMap<Vec<u8>, Vec<u8>> = self
            .list()?
            .into_iter()
            .filter(|agent| !agent.token_hash.is_empty())
            .map(|agent| (token_index_key(&agent.token_hash), agent.id.into_bytes()))
            .collect();

        let mut ops = Vec::new();
        for (key, value) in self
            .kv
            .scan_prefix(cf::INDEXES, TOKEN_INDEX_PREFIX.as_bytes())?
        {
            let stale = wanted
                .get(key.as_ref())
                .is_none_or(|id| id.as_slice() != value.as_ref());
            if stale {
                ops.push(BatchOp::delete(cf::INDEXES, key.to_vec()));
            }
        }
        let count = wanted.len();
        for (key, id) in wanted {
            ops.push(BatchOp::put(cf::INDEXES, key, id));
        }
        if !ops.is_empty() {
            self.kv.batch_write(ops)?;
        }
        Ok(count)
    }

    /// Find the agent a token hash belongs to (an index lookup)
    ///
    /// The index entry is checked against the agent record, so a stale entry can never sign
    /// in as an agent whose token has changed.
    pub fn find_by_token_hash(&self, token_hash: &str) -> MemoryResult<Option<StoredAgent>> {
        if token_hash.is_empty() {
            return Ok(None);
        }
        let Some(agent_id) = self.kv.get(cf::INDEXES, &token_index_key(token_hash))? else {
            return Ok(None);
        };
        let Some(bytes) = self.kv.get(cf::AGENTS, &agent_id)? else {
            return Ok(None);
        };
        let stored = decode(&bytes)?;
        Ok((stored.token_hash == token_hash).then_some(stored))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidb_core::{OrgId, ScopeId, TeamId};
    use tempfile::TempDir;

    fn create_test_agent() -> Agent {
        Agent::new(OrgId::new(), TeamId::new(), "Test Agent", ScopeId::new())
    }

    fn open_store() -> (AgentStore, Arc<KvStore>, TempDir) {
        let dir = TempDir::new().unwrap();
        let kv = Arc::new(KvStore::open(dir.path()).unwrap());
        (AgentStore::new(Arc::clone(&kv)), kv, dir)
    }

    #[test]
    fn test_agent_store_persists_agent() {
        let (store, _kv, _dir) = open_store();

        // Create and store an agent
        let agent = create_test_agent();
        let token_hash = "hash_abc123";
        let capabilities = vec!["read".to_string(), "write".to_string()];

        store.store(&agent, token_hash, &capabilities).unwrap();

        // Retrieve it and verify
        let retrieved = store.get(&agent.id).unwrap();
        assert!(retrieved.is_some());

        let stored = retrieved.unwrap();
        assert_eq!(stored.name, "Test Agent");
        assert_eq!(stored.token_hash, token_hash);
        assert_eq!(stored.capabilities, capabilities);
        assert_eq!(stored.status, "active");
        assert!(stored.token_expires_at.is_none());
    }

    #[test]
    fn test_agent_store_lists_agents() {
        let (store, _kv, _dir) = open_store();

        // Create multiple agents
        let agent1 = create_test_agent();
        let agent2 = create_test_agent();

        store.store(&agent1, "hash1", &[]).unwrap();
        store.store(&agent2, "hash2", &[]).unwrap();

        // List all agents
        let agents = store.list().unwrap();
        assert_eq!(agents.len(), 2);
    }

    #[test]
    fn test_agent_store_deletes_agent() {
        let (store, _kv, _dir) = open_store();

        let agent = create_test_agent();
        store.store(&agent, "hash", &[]).unwrap();

        // Verify it exists
        assert!(store.get(&agent.id).unwrap().is_some());

        // Delete it
        store.delete(&agent.id).unwrap();

        // Verify it's gone, and so is its token
        assert!(store.get(&agent.id).unwrap().is_none());
        assert!(store.find_by_token_hash("hash").unwrap().is_none());
    }

    #[test]
    fn test_agent_store_updates_agent() {
        let (store, _kv, _dir) = open_store();

        let agent = create_test_agent();
        store.store(&agent, "hash", &[]).unwrap();

        // Get and update
        let mut stored = store.get(&agent.id).unwrap().unwrap();
        stored.name = "Updated Agent".to_string();
        stored.status = "suspended".to_string();

        store.update(&stored).unwrap();

        // Verify the update
        let retrieved = store.get(&agent.id).unwrap().unwrap();
        assert_eq!(retrieved.name, "Updated Agent");
        assert_eq!(retrieved.status, "suspended");
    }

    #[test]
    fn test_agent_store_finds_by_token_hash() {
        let (store, _kv, _dir) = open_store();

        let agent = create_test_agent();
        let token_hash = "unique_hash_123";
        store.store(&agent, token_hash, &[]).unwrap();

        // Find by token hash
        let found = store.find_by_token_hash(token_hash).unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, agent.id.to_string());

        // Not found case
        let not_found = store.find_by_token_hash("nonexistent").unwrap();
        assert!(not_found.is_none());
        assert!(store.find_by_token_hash("").unwrap().is_none());
    }

    #[test]
    fn test_put_replacing_a_record_revokes_its_old_token() {
        let (store, _kv, _dir) = open_store();
        let agent = create_test_agent();
        store.store(&agent, "first_hash", &[]).unwrap();

        let mut replaced = store.get(&agent.id).unwrap().unwrap();
        replaced.token_hash = "second_hash".to_string();
        store.put(&replaced).unwrap();

        assert!(store.find_by_token_hash("first_hash").unwrap().is_none());
        assert!(store.find_by_token_hash("second_hash").unwrap().is_some());
    }

    #[test]
    fn test_token_rotation_revokes_old_token() {
        let (store, _kv, _dir) = open_store();
        let agent = create_test_agent();
        store.store(&agent, "old_hash", &[]).unwrap();

        let expires = (chrono::Utc::now() + chrono::Duration::days(30)).to_rfc3339();
        let rotated = store
            .rotate_token(&agent.id, "new_hash", Some(expires.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(rotated.token_expires_at.as_deref(), Some(expires.as_str()));

        assert!(store.find_by_token_hash("old_hash").unwrap().is_none());
        let found = store.find_by_token_hash("new_hash").unwrap().unwrap();
        assert_eq!(found.id, agent.id.to_string());
        assert_eq!(found.token_expires_at, Some(expires));

        // Rotating an unknown agent changes nothing
        assert!(store
            .rotate_token(&AgentId::new(), "other", None)
            .unwrap()
            .is_none());
    }

    /// A profile update based on a record read before a rotation must not bring the revoked
    /// token back
    #[test]
    fn test_stale_update_cannot_revive_rotated_token() {
        let (store, _kv, _dir) = open_store();
        let agent = create_test_agent();
        store.store(&agent, "old_hash", &[]).unwrap();

        let mut stale = store.get(&agent.id).unwrap().unwrap(); // read...
        store.rotate_token(&agent.id, "new_hash", None).unwrap(); // ...rotated meanwhile
        stale.name = "renamed".into();
        store.update(&stale).unwrap(); // ...then written back

        assert!(store.find_by_token_hash("old_hash").unwrap().is_none());
        let current = store.find_by_token_hash("new_hash").unwrap().unwrap();
        assert_eq!(current.name, "renamed");
    }

    #[test]
    fn test_update_keeps_token_expiry() {
        let (store, _kv, _dir) = open_store();
        let agent = create_test_agent();
        store.store(&agent, "hash", &[]).unwrap();
        let expires = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
        store
            .set_token_expiry(&agent.id, Some(expires.clone()))
            .unwrap();

        let mut stored = store.get(&agent.id).unwrap().unwrap();
        stored.token_expires_at = None; // a client must not be able to lift the expiry
        stored.name = "renamed".into();
        store.update(&stored).unwrap();
        assert_eq!(
            store.get(&agent.id).unwrap().unwrap().token_expires_at,
            Some(expires)
        );
    }

    #[test]
    fn test_update_does_not_resurrect_deleted_agent() {
        let (store, _kv, _dir) = open_store();
        let agent = create_test_agent();
        store.store(&agent, "hash", &[]).unwrap();

        let stale = store.get(&agent.id).unwrap().unwrap();
        store.delete(&agent.id).unwrap();
        let err = store.update(&stale).unwrap_err();
        assert!(matches!(err, MemoryError::NotFound { .. }), "{}", err);
        assert!(store.get(&agent.id).unwrap().is_none());
        assert!(store.find_by_token_hash("hash").unwrap().is_none());
    }

    #[test]
    fn test_token_expiry() {
        let mut agent = StoredAgent::default();
        assert!(!agent.token_expired());
        agent.token_expires_at =
            Some((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339());
        assert!(!agent.token_expired());
        agent.token_expires_at =
            Some((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339());
        assert!(agent.token_expired());
        agent.token_expires_at = Some("not a date".into());
        assert!(
            agent.token_expired(),
            "an unparseable expiry must fail closed"
        );
    }

    #[test]
    fn test_legacy_record_without_new_fields_loads() {
        let (store, kv, _dir) = open_store();
        let legacy = serde_json::json!({
            "id": "a1", "name": "old", "org_id": "o", "team_id": "t",
            "private_scope_id": "p", "status": "active", "capabilities": [],
            "token_hash": "h", "created_at": "x", "last_active_at": "y"
        });
        kv.put(cf::AGENTS, b"a1", &serde_json::to_vec(&legacy).unwrap())
            .unwrap();
        let agents = store.list().unwrap();
        assert_eq!(agents.len(), 1);
        assert!(agents[0].token_expires_at.is_none());
        // And a record without an expiry is written without the field
        store.put(&agents[0]).unwrap();
        let raw = kv.get(cf::AGENTS, b"a1").unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("token_expires_at"));
    }

    #[test]
    fn test_rebuild_token_index_for_legacy_agents() {
        let (store, kv, _dir) = open_store();
        // A record written without an index entry (older versions)
        let agent = create_test_agent();
        let mut stored = StoredAgent::from(&agent);
        stored.token_hash = "legacy_hash".into();
        kv.put(
            cf::AGENTS,
            agent.id.to_string().as_bytes(),
            &serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        // ...and a stale entry pointing at an agent that no longer has that token
        kv.put(
            cf::INDEXES,
            &token_index_key("stale_hash"),
            agent.id.to_string().as_bytes(),
        )
        .unwrap();

        assert!(store.find_by_token_hash("legacy_hash").unwrap().is_none());
        assert_eq!(store.rebuild_token_index().unwrap(), 1);
        assert!(store.find_by_token_hash("legacy_hash").unwrap().is_some());
        assert!(store.find_by_token_hash("stale_hash").unwrap().is_none());
        assert!(kv
            .get(cf::INDEXES, &token_index_key("stale_hash"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn test_concurrent_rotations_leave_one_working_token() {
        let (store, _kv, _dir) = open_store();
        let store = Arc::new(store);
        let agent = create_test_agent();
        store.store(&agent, "start", &[]).unwrap();

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = Arc::clone(&store);
                let id = agent.id;
                std::thread::spawn(move || {
                    for j in 0..25 {
                        store
                            .rotate_token(&id, &format!("hash_{}_{}", i, j), None)
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let current = store.get(&agent.id).unwrap().unwrap();
        let working: Vec<String> = (0..8)
            .flat_map(|i| (0..25).map(move |j| format!("hash_{}_{}", i, j)))
            .chain(["start".to_string()])
            .filter(|h| store.find_by_token_hash(h).unwrap().is_some())
            .collect();
        assert_eq!(working, vec![current.token_hash]);
    }

    #[test]
    fn test_agent_store_persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        let agent_id: AgentId;

        // First: create and store
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = AgentStore::new(kv);
            let agent = create_test_agent();
            agent_id = agent.id;
            store
                .store(&agent, "persistent_hash", &["cap1".to_string()])
                .unwrap();
        }

        // Second: reopen and verify persistence
        {
            let kv = Arc::new(KvStore::open(dir.path()).unwrap());
            let store = AgentStore::new(kv);

            let retrieved = store.get(&agent_id).unwrap();
            assert!(
                retrieved.is_some(),
                "Agent should persist after reopening KvStore"
            );

            let stored = retrieved.unwrap();
            assert_eq!(stored.token_hash, "persistent_hash");
            assert_eq!(stored.capabilities, vec!["cap1".to_string()]);
            assert!(store
                .find_by_token_hash("persistent_hash")
                .unwrap()
                .is_some());
        }
    }
}
