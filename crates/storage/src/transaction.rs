//! Transaction Manager - BEGIN/COMMIT/ROLLBACK support
//!
//! Provides ACID transaction semantics for database operations:
//! - BEGIN: Start a new transaction
//! - COMMIT: Persist all operations in the transaction
//! - ROLLBACK: Discard all operations in the transaction
//!
//! Transactions are isolated and operations are buffered until commit.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::RwLock;
use uuid::Uuid;

use crate::error::{StorageError, StorageResult};
use crate::wal::{EntryType, WalWriter};

/// Unique transaction identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransactionId(pub Uuid);

impl TransactionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TransactionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Transaction state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionState {
    /// Transaction is active and accepting operations
    Active,
    /// Transaction is being committed
    Committing,
    /// Transaction has been committed
    Committed,
    /// Transaction has been rolled back
    RolledBack,
}

/// Represents an operation within a transaction
#[derive(Debug, Clone)]
pub enum TransactionOp {
    /// Write operation: (key, value)
    Write { key: Bytes, value: Bytes },
    /// Delete operation: key
    Delete { key: Bytes },
}

/// A single transaction
#[derive(Debug)]
pub struct Transaction {
    /// Unique transaction ID
    pub id: TransactionId,
    /// Current state
    pub state: TransactionState,
    /// Buffered operations (not yet committed)
    pub operations: Vec<TransactionOp>,
    /// Timestamp when transaction started (unix millis)
    pub start_time: u64,
}

impl Transaction {
    /// Create a new transaction
    pub fn new() -> Self {
        Self {
            id: TransactionId::new(),
            state: TransactionState::Active,
            operations: Vec::new(),
            start_time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64,
        }
    }

    /// Add a write operation to the transaction
    pub fn write(&mut self, key: Bytes, value: Bytes) -> StorageResult<()> {
        if self.state != TransactionState::Active {
            return Err(StorageError::TransactionNotActive {
                id: self.id.0.to_string(),
            });
        }
        self.operations.push(TransactionOp::Write { key, value });
        Ok(())
    }

    /// Add a delete operation to the transaction
    pub fn delete(&mut self, key: Bytes) -> StorageResult<()> {
        if self.state != TransactionState::Active {
            return Err(StorageError::TransactionNotActive {
                id: self.id.0.to_string(),
            });
        }
        self.operations.push(TransactionOp::Delete { key });
        Ok(())
    }

    /// Get the number of operations in this transaction
    pub fn operation_count(&self) -> usize {
        self.operations.len()
    }
}

impl Default for Transaction {
    fn default() -> Self {
        Self::new()
    }
}

/// Transaction Manager - coordinates multiple concurrent transactions
pub struct TransactionManager {
    /// Active transactions indexed by ID
    transactions: RwLock<HashMap<TransactionId, Transaction>>,
    /// WAL writer for durability
    wal: Option<Arc<WalWriter>>,
    /// Transaction counter for statistics
    tx_count: AtomicU64,
    /// Commit counter for statistics
    commit_count: AtomicU64,
    /// Rollback counter for statistics
    rollback_count: AtomicU64,
}

impl TransactionManager {
    /// Create a new transaction manager
    pub fn new() -> Self {
        Self {
            transactions: RwLock::new(HashMap::new()),
            wal: None,
            tx_count: AtomicU64::new(0),
            commit_count: AtomicU64::new(0),
            rollback_count: AtomicU64::new(0),
        }
    }

    /// Create a new transaction manager with WAL support
    pub fn with_wal(wal: Arc<WalWriter>) -> Self {
        Self {
            transactions: RwLock::new(HashMap::new()),
            wal: Some(wal),
            tx_count: AtomicU64::new(0),
            commit_count: AtomicU64::new(0),
            rollback_count: AtomicU64::new(0),
        }
    }

    /// BEGIN - Start a new transaction
    pub fn begin(&self) -> TransactionId {
        let tx = Transaction::new();
        let id = tx.id;

        self.transactions.write().insert(id, tx);
        self.tx_count.fetch_add(1, Ordering::Relaxed);

        // Log transaction begin to WAL
        if let Some(ref wal) = self.wal {
            let payload = Bytes::from(id.0.as_bytes().to_vec());
            let _ = wal.append(EntryType::TxBegin, payload);
        }

        id
    }

    /// COMMIT - Persist all operations in the transaction
    pub fn commit(&self, id: TransactionId) -> StorageResult<Vec<TransactionOp>> {
        let mut transactions = self.transactions.write();

        let tx = transactions
            .get_mut(&id)
            .ok_or_else(|| StorageError::TransactionNotFound {
                id: id.0.to_string(),
            })?;

        if tx.state != TransactionState::Active {
            return Err(StorageError::TransactionNotActive {
                id: id.0.to_string(),
            });
        }

        tx.state = TransactionState::Committing;

        // Log commit to WAL
        if let Some(ref wal) = self.wal {
            let payload = Bytes::from(id.0.as_bytes().to_vec());
            wal.append(EntryType::TxCommit, payload)?;
        }

        tx.state = TransactionState::Committed;

        // Return operations for the caller to apply
        let operations = tx.operations.clone();

        // Remove from active transactions
        transactions.remove(&id);

        self.commit_count.fetch_add(1, Ordering::Relaxed);

        Ok(operations)
    }

    /// ROLLBACK - Discard all operations in the transaction
    pub fn rollback(&self, id: TransactionId) -> StorageResult<()> {
        let mut transactions = self.transactions.write();

        let tx = transactions
            .get_mut(&id)
            .ok_or_else(|| StorageError::TransactionNotFound {
                id: id.0.to_string(),
            })?;

        if tx.state != TransactionState::Active {
            return Err(StorageError::TransactionNotActive {
                id: id.0.to_string(),
            });
        }

        tx.state = TransactionState::RolledBack;

        // Log rollback to WAL
        if let Some(ref wal) = self.wal {
            let payload = Bytes::from(id.0.as_bytes().to_vec());
            let _ = wal.append(EntryType::TxRollback, payload);
        }

        // Remove from active transactions (operations are discarded)
        transactions.remove(&id);

        self.rollback_count.fetch_add(1, Ordering::Relaxed);

        Ok(())
    }

    /// Add a write operation to a transaction
    pub fn write(&self, id: TransactionId, key: Bytes, value: Bytes) -> StorageResult<()> {
        let mut transactions = self.transactions.write();

        let tx = transactions
            .get_mut(&id)
            .ok_or_else(|| StorageError::TransactionNotFound {
                id: id.0.to_string(),
            })?;

        tx.write(key, value)
    }

    /// Add a delete operation to a transaction
    pub fn delete(&self, id: TransactionId, key: Bytes) -> StorageResult<()> {
        let mut transactions = self.transactions.write();

        let tx = transactions
            .get_mut(&id)
            .ok_or_else(|| StorageError::TransactionNotFound {
                id: id.0.to_string(),
            })?;

        tx.delete(key)
    }

    /// Get transaction statistics
    pub fn stats(&self) -> TransactionStats {
        TransactionStats {
            active_count: self.transactions.read().len(),
            total_started: self.tx_count.load(Ordering::Relaxed),
            total_committed: self.commit_count.load(Ordering::Relaxed),
            total_rolled_back: self.rollback_count.load(Ordering::Relaxed),
        }
    }

    /// Get the number of active transactions
    pub fn active_count(&self) -> usize {
        self.transactions.read().len()
    }
}

impl Default for TransactionManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Transaction statistics
#[derive(Debug, Clone)]
pub struct TransactionStats {
    /// Number of currently active transactions
    pub active_count: usize,
    /// Total transactions started
    pub total_started: u64,
    /// Total transactions committed
    pub total_committed: u64,
    /// Total transactions rolled back
    pub total_rolled_back: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transaction_begin_commit() {
        let manager = TransactionManager::new();

        // BEGIN
        let tx_id = manager.begin();
        assert_eq!(manager.active_count(), 1);

        // Add some operations
        manager
            .write(tx_id, Bytes::from("key1"), Bytes::from("value1"))
            .unwrap();
        manager
            .write(tx_id, Bytes::from("key2"), Bytes::from("value2"))
            .unwrap();

        // COMMIT
        let operations = manager.commit(tx_id).unwrap();
        assert_eq!(operations.len(), 2);
        assert_eq!(manager.active_count(), 0);

        // Verify stats
        let stats = manager.stats();
        assert_eq!(stats.total_started, 1);
        assert_eq!(stats.total_committed, 1);
        assert_eq!(stats.total_rolled_back, 0);
    }

    #[test]
    fn test_transaction_begin_rollback() {
        let manager = TransactionManager::new();

        // BEGIN
        let tx_id = manager.begin();
        assert_eq!(manager.active_count(), 1);

        // Add some operations
        manager
            .write(tx_id, Bytes::from("key1"), Bytes::from("value1"))
            .unwrap();
        manager.delete(tx_id, Bytes::from("key2")).unwrap();

        // ROLLBACK
        manager.rollback(tx_id).unwrap();
        assert_eq!(manager.active_count(), 0);

        // Verify stats
        let stats = manager.stats();
        assert_eq!(stats.total_started, 1);
        assert_eq!(stats.total_committed, 0);
        assert_eq!(stats.total_rolled_back, 1);
    }

    #[test]
    fn test_transaction_not_found() {
        let manager = TransactionManager::new();

        let fake_id = TransactionId::new();

        let result = manager.commit(fake_id);
        assert!(matches!(
            result,
            Err(StorageError::TransactionNotFound { .. })
        ));

        let result = manager.rollback(fake_id);
        assert!(matches!(
            result,
            Err(StorageError::TransactionNotFound { .. })
        ));
    }

    #[test]
    fn test_commit_after_commit_fails() {
        let manager = TransactionManager::new();

        let tx_id = manager.begin();
        manager.commit(tx_id).unwrap();

        // Second commit should fail (transaction no longer exists)
        let result = manager.commit(tx_id);
        assert!(matches!(
            result,
            Err(StorageError::TransactionNotFound { .. })
        ));
    }

    #[test]
    fn test_rollback_after_commit_fails() {
        let manager = TransactionManager::new();

        let tx_id = manager.begin();
        manager.commit(tx_id).unwrap();

        // Rollback should fail (transaction no longer exists)
        let result = manager.rollback(tx_id);
        assert!(matches!(
            result,
            Err(StorageError::TransactionNotFound { .. })
        ));
    }

    #[test]
    fn test_multiple_concurrent_transactions() {
        let manager = TransactionManager::new();

        // Start multiple transactions
        let tx1 = manager.begin();
        let tx2 = manager.begin();
        let tx3 = manager.begin();

        assert_eq!(manager.active_count(), 3);

        // Add operations to each
        manager
            .write(tx1, Bytes::from("tx1_key"), Bytes::from("tx1_value"))
            .unwrap();
        manager
            .write(tx2, Bytes::from("tx2_key"), Bytes::from("tx2_value"))
            .unwrap();
        manager
            .write(tx3, Bytes::from("tx3_key"), Bytes::from("tx3_value"))
            .unwrap();

        // Commit tx1, rollback tx2
        let ops1 = manager.commit(tx1).unwrap();
        assert_eq!(ops1.len(), 1);

        manager.rollback(tx2).unwrap();

        // tx3 still active
        assert_eq!(manager.active_count(), 1);

        let ops3 = manager.commit(tx3).unwrap();
        assert_eq!(ops3.len(), 1);

        assert_eq!(manager.active_count(), 0);

        let stats = manager.stats();
        assert_eq!(stats.total_started, 3);
        assert_eq!(stats.total_committed, 2);
        assert_eq!(stats.total_rolled_back, 1);
    }

    #[test]
    fn test_transaction_operations() {
        let mut tx = Transaction::new();

        tx.write(Bytes::from("key1"), Bytes::from("value1"))
            .unwrap();
        tx.write(Bytes::from("key2"), Bytes::from("value2"))
            .unwrap();
        tx.delete(Bytes::from("key3")).unwrap();

        assert_eq!(tx.operation_count(), 3);

        // Verify operations
        match &tx.operations[0] {
            TransactionOp::Write { key, value } => {
                assert_eq!(key.as_ref(), b"key1");
                assert_eq!(value.as_ref(), b"value1");
            }
            _ => panic!("Expected Write operation"),
        }

        match &tx.operations[2] {
            TransactionOp::Delete { key } => {
                assert_eq!(key.as_ref(), b"key3");
            }
            _ => panic!("Expected Delete operation"),
        }
    }
}
