//! Elicitation state management for MCP source control dialogs.
//! Stores pending elicitations keyed by UUID, expires after 5 minutes.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const EXPIRY: Duration = Duration::from_secs(300); // 5 minutes

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ElicitationAction {
    /// Resume a iris_doc(mode=put) write
    Put,
    /// Resume an iris_source_control execute action
    ScmExecute,
}

impl ElicitationAction {
    /// #551: the tool call that redeems a grant of this kind, for a refusal that names it.
    pub fn redeemed_by(&self) -> &'static str {
        match self {
            Self::Put => "iris_doc (mode=put, elicitation_id, elicitation_answer)",
            Self::ScmExecute => "iris_source_control (elicitation_id, answer)",
        }
    }
}

/// Serde-friendly mirror of [`PendingElicitation`] without the non-serializable [`Instant`].
/// Used for serialization, deserialization, and persistence of elicitation state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingElicitationRecord {
    pub id: String,
    pub document: String,
    pub action: ElicitationAction,
    pub content: Option<String>,
    pub scm_action_id: Option<String>,
    pub namespace: String,
}

#[derive(Debug, Clone)]
pub struct PendingElicitation {
    pub id: String,
    pub document: String,
    pub action: ElicitationAction,
    /// Document content to write on resume (Put only)
    pub content: Option<String>,
    /// SCM action id to execute on resume (ScmExecute only)
    pub scm_action_id: Option<String>,
    pub namespace: String,
    pub expires_at: Instant,
}

/// TTL for a cached "this document is checked out by me" entry. Kept short so a
/// stale entry (e.g. someone reverted the checkout out-of-band) self-heals quickly;
/// the IRIS-side write rejection is the ultimate backstop, and any SCM action we run
/// on the doc invalidates the entry immediately (see [`CheckoutCache::invalidate`]).
const CHECKOUT_CACHE_TTL: Duration = Duration::from_secs(60);

/// Session-scoped cache of documents we have already checked out under this connection.
///
/// The pre-write SCM probe (query MenuItems / UserAction) is one IRIS round-trip per write.
/// On repeated writes to the same doc that probe returns the same "already checked out by
/// me → proceed" answer every time, so we cache it.
///
/// Keyed by `(namespace, document)`. Entries expire after [`CHECKOUT_CACHE_TTL`] and are
/// cleared explicitly whenever an SCM action (undo checkout, check-in, disconnect) runs on
/// the doc. A cached write that IRIS still rejects must clear its own entry so the retry
/// re-probes rather than looping on a bad cache.
#[derive(Clone, Default)]
pub struct CheckoutCache(Arc<Mutex<HashMap<(String, String), Instant>>>);

impl CheckoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(namespace: &str, document: &str) -> (String, String) {
        (namespace.to_string(), document.to_string())
    }

    /// Record that `document` in `namespace` is checked out by us (or freely writable),
    /// so subsequent writes can skip the pre-write SCM probe until the entry expires.
    pub fn mark(&self, namespace: &str, document: &str) {
        self.0.lock().unwrap().insert(
            Self::key(namespace, document),
            Instant::now() + CHECKOUT_CACHE_TTL,
        );
    }

    /// Returns true if we have a live (non-expired) checkout entry for this document.
    /// Expired entries are removed on access so a cache miss always re-probes IRIS.
    pub fn is_checked_out(&self, namespace: &str, document: &str) -> bool {
        let mut store = self.0.lock().unwrap();
        let key = Self::key(namespace, document);
        match store.get(&key) {
            Some(expires) if Instant::now() <= *expires => true,
            Some(_) => {
                store.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Drop the cached checkout entry for this document — call after any SCM action that
    /// changes checkout state (undo/checkin/disconnect) or after a write IRIS rejected.
    pub fn invalidate(&self, namespace: &str, document: &str) {
        self.0
            .lock()
            .unwrap()
            .remove(&Self::key(namespace, document));
    }
}

/// What a [`ElicitationStore::lookup`] found — three outcomes, not two.
///
/// `Expired` and `NotFound` are different facts and the caller must be able to say which: one means
/// "you were too slow", the other means "that id was never here" (a typo, or a restart — the store is
/// in-memory and is rebuilt empty on every server start). Reporting the first for the second sends the
/// reader to the wrong remedy.
#[derive(Debug)]
pub enum LookupResult {
    Found(PendingElicitation),
    /// The entry existed and its 5-minute window has passed. It has been removed.
    Expired,
    /// No entry with that id, in this process, ever.
    NotFound,
}

impl LookupResult {
    /// The entry, if there was a live one. For call sites that genuinely do not need to tell the two
    /// miss cases apart — a test asserting presence, say. Production paths should match instead, so
    /// the distinction reaches the user.
    pub fn found(self) -> Option<PendingElicitation> {
        match self {
            LookupResult::Found(p) => Some(p),
            _ => None,
        }
    }

    pub fn is_found(&self) -> bool {
        matches!(self, LookupResult::Found(_))
    }
}

#[derive(Clone, Default)]
pub struct ElicitationStore(Arc<Mutex<HashMap<String, PendingElicitation>>>);

impl ElicitationStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a new pending elicitation and return its UUID.
    pub fn insert(
        &self,
        document: impl Into<String>,
        action: ElicitationAction,
        content: Option<String>,
        scm_action_id: Option<String>,
        namespace: impl Into<String>,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let entry = PendingElicitation {
            id: id.clone(),
            document: document.into(),
            action,
            content,
            scm_action_id,
            namespace: namespace.into(),
            expires_at: Instant::now() + EXPIRY,
        };
        self.0.lock().unwrap().insert(id.clone(), entry);
        id
    }

    /// Look up a pending elicitation by id.
    ///
    /// #305: this returned `Option`, which collapsed three different facts — the id expired, the id
    /// never existed, or the entry was lost when the server restarted. Both callers then answered
    /// `ELICITATION_EXPIRED` for all of them, a claim about elapsed time that is false for two of the
    /// three, and one that tells the user to retry faster when that is not the remedy. The messages
    /// even hedged — "expired or not found" — while the code asserted it knew.
    ///
    /// `log_store::get` already refuses to do this, with the note "Does NOT evict — preserves
    /// LOG_EXPIRED vs LOG_NOT_FOUND distinction". Same repo, same shape of state; this now matches it.
    pub fn lookup(&self, id: &str) -> LookupResult {
        let mut store = self.0.lock().unwrap();
        match store.get(id) {
            None => LookupResult::NotFound,
            Some(entry) => {
                if Instant::now() > entry.expires_at {
                    store.remove(id);
                    LookupResult::Expired
                } else {
                    LookupResult::Found(entry.clone())
                }
            }
        }
    }

    /// Remove a pending elicitation.
    pub fn clear(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }

    /// Remove all expired entries. Returns the count of removed entries.
    pub fn sweep(&self) -> usize {
        let mut store = self.0.lock().unwrap();
        let now = std::time::Instant::now();
        let expired: Vec<String> = store
            .iter()
            .filter(|(_, e)| now > e.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired.len();
        for key in expired {
            store.remove(&key);
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_insert_returns_uuid() {
        let store = ElicitationStore::new();
        let id = store.insert("Foo.cls", ElicitationAction::Put, None, None, "USER");
        assert!(!id.is_empty());
    }

    #[test]
    fn test_lookup_finds_inserted() {
        let store = ElicitationStore::new();
        let id = store.insert(
            "Foo.cls",
            ElicitationAction::Put,
            Some("content".into()),
            None,
            "USER",
        );
        let pending = store.lookup(&id).found().expect("should find it");
        assert_eq!(pending.document, "Foo.cls");
        assert_eq!(pending.namespace, "USER");
        assert_eq!(pending.content.as_deref(), Some("content"));
    }

    #[test]
    fn test_lookup_missing_returns_none() {
        let store = ElicitationStore::new();
        assert!(matches!(
            store.lookup("nonexistent-id"),
            LookupResult::NotFound
        ));
    }

    #[test]
    fn test_clear_removes_entry() {
        let store = ElicitationStore::new();
        let id = store.insert(
            "Bar.cls",
            ElicitationAction::ScmExecute,
            None,
            Some("CheckOut".into()),
            "USER",
        );
        store.clear(&id);
        assert!(!store.lookup(&id).is_found());
    }

    #[test]
    fn test_sweep_empty_store() {
        let store = ElicitationStore::new();
        assert_eq!(store.sweep(), 0);
    }

    #[test]
    fn test_sweep_removes_nothing_fresh() {
        let store = ElicitationStore::new();
        store.insert("A.cls", ElicitationAction::Put, None, None, "USER");
        store.insert("B.cls", ElicitationAction::Put, None, None, "USER");
        assert_eq!(store.sweep(), 0, "fresh entries should not be swept");
    }

    #[test]
    fn test_scm_execute_action_fields() {
        let store = ElicitationStore::new();
        let id = store.insert(
            "App.cls",
            ElicitationAction::ScmExecute,
            None,
            Some("CheckIn".into()),
            "MYNS",
        );
        let p = store.lookup(&id).found().unwrap();
        assert!(matches!(p.action, ElicitationAction::ScmExecute));
        assert_eq!(p.scm_action_id.as_deref(), Some("CheckIn"));
        assert_eq!(p.namespace, "MYNS");
    }

    // ── Serde tests ──────────────────────────────────────────────────────────

    #[test]
    fn serde_action_put_roundtrip() {
        let action = ElicitationAction::Put;
        let json = serde_json::to_string(&action).expect("serialize Put");
        let back: ElicitationAction = serde_json::from_str(&json).expect("deserialize Put");
        assert_eq!(back, ElicitationAction::Put);
    }

    #[test]
    fn serde_action_scm_execute_roundtrip() {
        let action = ElicitationAction::ScmExecute;
        let json = serde_json::to_string(&action).expect("serialize ScmExecute");
        let back: ElicitationAction = serde_json::from_str(&json).expect("deserialize ScmExecute");
        assert_eq!(back, ElicitationAction::ScmExecute);
    }

    #[test]
    fn serde_action_put_json_value() {
        let action = ElicitationAction::Put;
        let v: serde_json::Value = serde_json::to_value(&action).unwrap();
        assert_eq!(v, serde_json::Value::String("Put".to_string()));
    }

    #[test]
    fn serde_action_scm_execute_json_value() {
        let action = ElicitationAction::ScmExecute;
        let v: serde_json::Value = serde_json::to_value(&action).unwrap();
        assert_eq!(v, serde_json::Value::String("ScmExecute".to_string()));
    }

    #[test]
    fn serde_action_unknown_variant_fails() {
        let result: Result<ElicitationAction, _> = serde_json::from_str("\"UnknownVariant\"");
        assert!(
            result.is_err(),
            "deserializing an unknown variant must fail"
        );
    }

    #[test]
    fn serde_record_put_roundtrip() {
        let record = PendingElicitationRecord {
            id: "test-id-1".into(),
            document: "Pkg.Foo.cls".into(),
            action: ElicitationAction::Put,
            content: Some("Class Pkg.Foo {}".into()),
            scm_action_id: None,
            namespace: "USER".into(),
        };
        let json = serde_json::to_string(&record).expect("serialize record");
        let back: PendingElicitationRecord =
            serde_json::from_str(&json).expect("deserialize record");
        assert_eq!(back, record);
    }

    #[test]
    fn serde_record_scm_execute_roundtrip() {
        let record = PendingElicitationRecord {
            id: "test-id-2".into(),
            document: "App.Router.cls".into(),
            action: ElicitationAction::ScmExecute,
            content: None,
            scm_action_id: Some("CheckIn".into()),
            namespace: "PRODUCTION".into(),
        };
        let json = serde_json::to_string(&record).expect("serialize scm record");
        let back: PendingElicitationRecord =
            serde_json::from_str(&json).expect("deserialize scm record");
        assert_eq!(back, record);
        assert_eq!(back.scm_action_id.as_deref(), Some("CheckIn"));
        assert!(back.content.is_none());
    }

    #[test]
    fn serde_record_optional_fields_none() {
        let record = PendingElicitationRecord {
            id: "test-id-3".into(),
            document: "X.cls".into(),
            action: ElicitationAction::Put,
            content: None,
            scm_action_id: None,
            namespace: "NS".into(),
        };
        let json = serde_json::to_string(&record).unwrap();
        let back: PendingElicitationRecord = serde_json::from_str(&json).unwrap();
        assert!(back.content.is_none());
        assert!(back.scm_action_id.is_none());
    }

    #[test]
    fn serde_record_missing_required_field_fails() {
        // "namespace" field is intentionally omitted — deserialization must fail.
        let json =
            r#"{"id":"x","document":"X.cls","action":"Put","content":null,"scm_action_id":null}"#;
        let result: Result<PendingElicitationRecord, _> = serde_json::from_str(json);
        assert!(
            result.is_err(),
            "missing required field 'namespace' must fail"
        );
    }

    #[test]
    fn serde_record_from_raw_json() {
        let json = r#"{
            "id": "abc-123",
            "document": "My.Doc.cls",
            "action": "ScmExecute",
            "content": null,
            "scm_action_id": "GetLatest",
            "namespace": "LIVE"
        }"#;
        let record: PendingElicitationRecord = serde_json::from_str(json).expect("parse raw JSON");
        assert_eq!(record.id, "abc-123");
        assert_eq!(record.document, "My.Doc.cls");
        assert_eq!(record.action, ElicitationAction::ScmExecute);
        assert_eq!(record.scm_action_id.as_deref(), Some("GetLatest"));
        assert_eq!(record.namespace, "LIVE");
        assert!(record.content.is_none());
    }

    #[test]
    fn test_lookup_expired_returns_none() {
        let store = ElicitationStore::new();
        let id = "expired-id-123".to_string();
        // Insert directly with an already-expired timestamp
        let entry = PendingElicitation {
            id: id.clone(),
            document: "Exp.cls".into(),
            action: ElicitationAction::Put,
            content: None,
            scm_action_id: None,
            namespace: "USER".into(),
            expires_at: Instant::now() - Duration::from_secs(1),
        };
        store.0.lock().unwrap().insert(id.clone(), entry);
        // Lookup should return None and remove the entry
        assert!(matches!(store.lookup(&id), LookupResult::Expired));
        // Entry should be removed from the store
        assert!(store.0.lock().unwrap().get(&id).is_none());
    }

    #[test]
    fn test_sweep_removes_expired_entries() {
        let store = ElicitationStore::new();
        // Insert one expired and one fresh entry
        let expired_id = "expired-sweep-id".to_string();
        let fresh_id = store.insert("Fresh.cls", ElicitationAction::Put, None, None, "USER");
        let expired_entry = PendingElicitation {
            id: expired_id.clone(),
            document: "Old.cls".into(),
            action: ElicitationAction::ScmExecute,
            content: None,
            scm_action_id: None,
            namespace: "USER".into(),
            expires_at: Instant::now() - Duration::from_secs(1),
        };
        store
            .0
            .lock()
            .unwrap()
            .insert(expired_id.clone(), expired_entry);
        let removed = store.sweep();
        assert_eq!(removed, 1, "should have removed exactly 1 expired entry");
        // Expired entry gone, fresh entry still there
        // NotFound, not Expired: sweep() REMOVED the entry, so its expiry is no longer knowable.
        // The two are different facts and this is the one that is true after a sweep.
        assert!(matches!(store.lookup(&expired_id), LookupResult::NotFound));
        assert!(store.lookup(&fresh_id).is_found());
    }

    // ── CheckoutCache ─────────────────────────────────────────────────────────
    #[test]
    fn test_checkout_cache_miss_by_default() {
        let cache = CheckoutCache::new();
        assert!(!cache.is_checked_out("USER", "Foo.cls"));
    }

    #[test]
    fn test_checkout_cache_hit_after_mark() {
        let cache = CheckoutCache::new();
        cache.mark("USER", "Foo.cls");
        assert!(cache.is_checked_out("USER", "Foo.cls"));
    }

    #[test]
    fn test_checkout_cache_is_keyed_by_namespace_and_doc() {
        let cache = CheckoutCache::new();
        cache.mark("USER", "Foo.cls");
        // Same doc, different namespace → miss.
        assert!(!cache.is_checked_out("DVP", "Foo.cls"));
        // Same namespace, different doc → miss.
        assert!(!cache.is_checked_out("USER", "Bar.cls"));
    }

    #[test]
    fn test_checkout_cache_invalidate_clears_entry() {
        let cache = CheckoutCache::new();
        cache.mark("USER", "Foo.cls");
        cache.invalidate("USER", "Foo.cls");
        assert!(!cache.is_checked_out("USER", "Foo.cls"));
    }

    #[test]
    fn test_checkout_cache_invalidate_missing_is_noop() {
        let cache = CheckoutCache::new();
        cache.invalidate("USER", "Nonexistent.cls"); // must not panic
        assert!(!cache.is_checked_out("USER", "Nonexistent.cls"));
    }

    #[test]
    fn test_checkout_cache_expired_entry_is_a_miss() {
        let cache = CheckoutCache::new();
        // Insert an already-expired entry directly (expires 1s in the past).
        cache.0.lock().unwrap().insert(
            ("USER".to_string(), "Old.cls".to_string()),
            Instant::now() - Duration::from_secs(1),
        );
        assert!(
            !cache.is_checked_out("USER", "Old.cls"),
            "expired entry must read as a miss"
        );
        // And the expired entry is evicted on access.
        assert!(cache.0.lock().unwrap().is_empty());
    }
}

// ─── kill grants (#532) ──────────────────────────────────────────────────────────────────────
//
// A sibling store, deliberately NOT a variant of `ElicitationAction` on the store above.
//
// `PendingElicitation.action` records which tool minted a grant. Until #551 it was read at NO call
// site — written at five, matched at none — so an id minted by `iris_doc(mode=put)` was redeemable
// at `iris_source_control(action=execute)`, and the reverse. Both redeem sites now check it. Adding a `GlobalKill` variant
// to that enum would make a grant to DELETE A GLOBAL redeemable as a document write, where
// `content` is `None` and becomes `unwrap_or("")` — an empty document written over the named one.
//
// The three-way `LookupResult` above is the discipline this copies. It is copied rather than
// shared because a kill grant has a FOURTH outcome the elicitation store has no concept of: a
// grant that was already redeemed. Without a tombstone that case collapses into `NotFound`, which
// tells a caller to check for a typo when the fact is "it already ran" — and for a destructive
// operation those two readings lead to opposite next actions.

/// A granted permission to kill one exact subtree, as it was seen at preview time.
#[derive(Debug, Clone)]
pub struct KillGrant {
    pub id: String,
    /// The namespace the preview ran in. The kill runs here too, never in a re-resolved one:
    /// `check_reload` can move the connection under a long-lived router between the two calls.
    pub namespace: String,
    /// Global name, `^`-stripped and already validated.
    pub name: String,
    /// The subscripts as rendered ObjectScript expressions, so the reference is reproduced
    /// exactly rather than re-derived from JSON that may deserialize differently.
    pub subscript_exprs: Vec<String>,
    /// One opaque fingerprint per node the preview showed, in walk order. Built by
    /// `tools::global::node_fingerprint` so this module needs no knowledge of a node's shape.
    pub fingerprints: Vec<String>,
    pub expires_at: Instant,
}

/// What a [`KillGrantStore::lookup`] found — FOUR outcomes.
///
/// `Consumed` is the one the elicitation store does not have, and the reason this type is not
/// shared with [`LookupResult`]. See the module comment above.
#[derive(Debug)]
pub enum GrantLookup {
    Found(Box<KillGrant>),
    /// The grant existed and its window passed. Removed, and a tombstone left in its place.
    Expired,
    /// The grant was redeemed already. A kill is not idempotent, so this must not read as a miss.
    Consumed,
    /// No grant with that id, in this process, ever.
    NotFound,
}

impl GrantLookup {
    pub fn is_found(&self) -> bool {
        matches!(self, GrantLookup::Found(_))
    }
}

/// Why an id is no longer live, kept after the grant itself is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tombstone {
    Expired,
    Consumed,
}

/// Grants to kill a global subtree, keyed by UUID, five minutes, single use.
///
/// Tombstones are swept on the same timer as the grants. After a sweep an id that expired does
/// read as `NotFound`, which is the honest limit of an in-memory store and is why the
/// `GLOBAL_CONFIRM_NOT_FOUND` message says "never existed here, or expired long enough ago to
/// have been swept" rather than claiming the id was never issued.
#[derive(Clone, Default)]
pub struct KillGrantStore {
    live: Arc<Mutex<HashMap<String, KillGrant>>>,
    spent: Arc<Mutex<HashMap<String, (Tombstone, Instant)>>>,
}

impl KillGrantStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint a grant. The caller is responsible for only calling this when the preview was
    /// COMPLETE — a grant over a subtree that was never fully enumerated cannot cover it.
    pub fn insert(
        &self,
        namespace: impl Into<String>,
        name: impl Into<String>,
        subscript_exprs: Vec<String>,
        fingerprints: Vec<String>,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let grant = KillGrant {
            id: id.clone(),
            namespace: namespace.into(),
            name: name.into(),
            subscript_exprs,
            fingerprints,
            expires_at: Instant::now() + EXPIRY,
        };
        self.live.lock().unwrap().insert(id.clone(), grant);
        id
    }

    /// Look up a grant WITHOUT consuming it. One lookup per call site, matched once.
    pub fn lookup(&self, id: &str) -> GrantLookup {
        let mut live = self.live.lock().unwrap();
        match live.get(id) {
            Some(g) if Instant::now() <= g.expires_at => GrantLookup::Found(Box::new(g.clone())),
            Some(_) => {
                live.remove(id);
                self.spent
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), (Tombstone::Expired, Instant::now()));
                GrantLookup::Expired
            }
            None => match self.spent.lock().unwrap().get(id) {
                Some((Tombstone::Consumed, _)) => GrantLookup::Consumed,
                Some((Tombstone::Expired, _)) => GrantLookup::Expired,
                None => GrantLookup::NotFound,
            },
        }
    }

    /// Spend a grant. Called BEFORE the kill runs, so a crash mid-kill cannot leave a grant that
    /// a retry would redeem against a subtree the first attempt already changed.
    pub fn consume(&self, id: &str) {
        self.live.lock().unwrap().remove(id);
        self.spent
            .lock()
            .unwrap()
            .insert(id.to_string(), (Tombstone::Consumed, Instant::now()));
    }

    /// Drop expired grants and the tombstones that have outlived their usefulness.
    ///
    /// A tombstone is kept for twice the grant window: long enough that a caller retrying a
    /// redeemed token still gets `Consumed` rather than `NotFound`, bounded so the map cannot grow
    /// without limit in a long-lived server.
    pub fn sweep(&self) -> usize {
        let now = Instant::now();
        let mut live = self.live.lock().unwrap();
        let dead: Vec<String> = live
            .iter()
            .filter(|(_, g)| now > g.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        let mut spent = self.spent.lock().unwrap();
        for k in &dead {
            live.remove(k);
            spent.insert(k.clone(), (Tombstone::Expired, now));
        }
        let count = dead.len();
        spent.retain(|_, (_, at)| now.duration_since(*at) < EXPIRY * 2);
        count
    }

    /// How many grants are live. For tests and diagnostics.
    pub fn live_count(&self) -> usize {
        self.live.lock().unwrap().len()
    }
}
