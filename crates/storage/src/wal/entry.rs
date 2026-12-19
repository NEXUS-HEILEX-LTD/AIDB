//! WAL Entry format
//!
//! Each entry contains:
//! - Header: Magic, version, sequence number, timestamp, type, length, checksum
//! - Payload: Serialized operation

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

use crate::error::{StorageError, StorageResult};

/// Magic bytes for WAL entry validation
pub const WAL_MAGIC: u32 = 0x41494442; // "AIDB"

/// Current WAL format version
pub const WAL_VERSION: u8 = 1;

/// Entry header size in bytes
pub const HEADER_SIZE: usize = 32;

/// Largest payload a single entry may carry. Writers reject larger payloads, and readers
/// treat a header claiming more as corruption instead of allocating for it.
pub const MAX_PAYLOAD_SIZE: usize = 1 << 30;

/// Type of WAL entry
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum EntryType {
    /// Memory object write
    MemoryWrite = 1,
    /// Memory object delete
    MemoryDelete = 2,
    /// Scope creation
    ScopeCreate = 3,
    /// Agent registration
    AgentRegister = 4,
    /// Blob reference write
    BlobWrite = 5,
    /// Index update
    IndexUpdate = 6,
    /// Transaction commit
    TxCommit = 7,
    /// Checkpoint marker
    Checkpoint = 8,
    /// Transaction begin
    TxBegin = 9,
    /// Transaction rollback
    TxRollback = 10,
    /// Memory object permanently removed (payload: the 16-byte memory id)
    MemoryPurge = 11,
}

impl TryFrom<u8> for EntryType {
    type Error = StorageError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(EntryType::MemoryWrite),
            2 => Ok(EntryType::MemoryDelete),
            3 => Ok(EntryType::ScopeCreate),
            4 => Ok(EntryType::AgentRegister),
            5 => Ok(EntryType::BlobWrite),
            6 => Ok(EntryType::IndexUpdate),
            7 => Ok(EntryType::TxCommit),
            8 => Ok(EntryType::Checkpoint),
            9 => Ok(EntryType::TxBegin),
            10 => Ok(EntryType::TxRollback),
            11 => Ok(EntryType::MemoryPurge),
            _ => Err(StorageError::Corruption {
                reason: format!("Unknown entry type: {}", value),
            }),
        }
    }
}

/// WAL entry header
#[derive(Debug, Clone)]
pub struct EntryHeader {
    /// Magic bytes for validation
    pub magic: u32,
    /// Format version
    pub version: u8,
    /// Entry type
    pub entry_type: EntryType,
    /// Monotonic sequence number
    pub sequence: u64,
    /// Timestamp (unix millis)
    pub timestamp: u64,
    /// Payload length
    pub payload_len: u32,
    /// CRC32 of payload
    pub checksum: u32,
}

impl EntryHeader {
    pub fn new(entry_type: EntryType, sequence: u64, payload_len: u32, checksum: u32) -> Self {
        Self {
            magic: WAL_MAGIC,
            version: WAL_VERSION,
            entry_type,
            sequence,
            // A clock set before 1970 must not panic the writer
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            payload_len,
            checksum,
        }
    }

    /// Serialize header to bytes
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(HEADER_SIZE);
        buf.put_u32_le(self.magic);
        buf.put_u8(self.version);
        buf.put_u8(self.entry_type as u8);
        buf.put_u64_le(self.sequence);
        buf.put_u64_le(self.timestamp);
        buf.put_u32_le(self.payload_len);
        buf.put_u32_le(self.checksum);
        // Padding to 32 bytes
        buf.put_u16_le(0);
        buf.freeze()
    }

    /// Deserialize header from bytes
    pub fn decode(mut data: &[u8]) -> StorageResult<Self> {
        if data.len() < HEADER_SIZE {
            return Err(StorageError::Corruption {
                reason: "Header too short".to_string(),
            });
        }

        let magic = data.get_u32_le();
        if magic != WAL_MAGIC {
            return Err(StorageError::Corruption {
                reason: format!("Invalid magic: {:x}", magic),
            });
        }

        let version = data.get_u8();
        if version != WAL_VERSION {
            return Err(StorageError::Corruption {
                reason: format!("Unsupported version: {}", version),
            });
        }

        let entry_type = EntryType::try_from(data.get_u8())?;
        let sequence = data.get_u64_le();
        let timestamp = data.get_u64_le();
        let payload_len = data.get_u32_le();
        let checksum = data.get_u32_le();
        let _padding = data.get_u16_le();

        Ok(Self {
            magic,
            version,
            entry_type,
            sequence,
            timestamp,
            payload_len,
            checksum,
        })
    }
}

/// Complete WAL entry with header and payload
#[derive(Debug, Clone)]
pub struct WalEntry {
    pub header: EntryHeader,
    pub payload: Bytes,
}

impl WalEntry {
    /// Create a new WAL entry
    pub fn new(entry_type: EntryType, sequence: u64, payload: Bytes) -> Self {
        let checksum = crc32fast::hash(&payload);
        let header = EntryHeader::new(entry_type, sequence, payload.len() as u32, checksum);
        Self { header, payload }
    }

    /// Serialize the entire entry
    pub fn encode(&self) -> Bytes {
        let header_bytes = self.header.encode();
        let mut buf = BytesMut::with_capacity(HEADER_SIZE + self.payload.len());
        buf.put(header_bytes);
        buf.put(self.payload.clone());
        buf.freeze()
    }

    /// Deserialize an entry from bytes
    pub fn decode(data: &[u8]) -> StorageResult<Self> {
        if data.len() < HEADER_SIZE {
            return Err(StorageError::Corruption {
                reason: "Entry too short".to_string(),
            });
        }

        let header = EntryHeader::decode(&data[..HEADER_SIZE])?;

        let payload_end = HEADER_SIZE + header.payload_len as usize;
        if data.len() < payload_end {
            return Err(StorageError::Corruption {
                reason: "Payload truncated".to_string(),
            });
        }

        let payload = Bytes::copy_from_slice(&data[HEADER_SIZE..payload_end]);

        // Verify checksum
        let computed = crc32fast::hash(&payload);
        if computed != header.checksum {
            return Err(StorageError::ChecksumMismatch {
                expected: format!("{:x}", header.checksum),
                actual: format!("{:x}", computed),
            });
        }

        Ok(Self { header, payload })
    }

    /// Total size of this entry on disk
    pub fn size(&self) -> usize {
        HEADER_SIZE + self.payload.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_entry_roundtrip() {
        let payload = Bytes::from("test payload data");
        let entry = WalEntry::new(EntryType::MemoryWrite, 42, payload.clone());

        let encoded = entry.encode();
        let decoded = WalEntry::decode(&encoded).unwrap();

        assert_eq!(decoded.header.sequence, 42);
        assert_eq!(decoded.header.entry_type, EntryType::MemoryWrite);
        assert_eq!(decoded.payload, payload);
    }

    #[test]
    fn test_checksum_validation() {
        let payload = Bytes::from("test payload");
        let entry = WalEntry::new(EntryType::MemoryWrite, 1, payload);

        let mut encoded = entry.encode().to_vec();
        // Corrupt the payload
        if let Some(last) = encoded.last_mut() {
            *last ^= 0xFF;
        }

        let result = WalEntry::decode(&encoded);
        assert!(matches!(result, Err(StorageError::ChecksumMismatch { .. })));
    }
}
