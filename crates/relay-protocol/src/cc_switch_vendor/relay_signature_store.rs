//! Relay-only provenance boundary. Reuses CC Switch canonical JSON and
//! synthetic tool ID conventions, not the single-user desktop session cache.
//! No prompts, raw API keys, or tool arguments are retained.
use super::{
    codex_chat_common::GEMINI_SKIP_THOUGHT_SIGNATURE, json_canonical::canonical_json_string,
    transform_gemini::is_synthesized_tool_call_id,
};
use relay_core::RelayError;
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

type Digest = [u8; 32];

fn invalid() -> RelayError {
    RelayError::InvalidInput("Gemini tool history requires verified signature provenance".into())
}
fn unavailable() -> RelayError {
    RelayError::Storage("signature provenance store unavailable".into())
}
fn hash_fields(fields: &[&str]) -> Digest {
    let mut ctx = Context::new(&SHA256);
    for field in fields {
        ctx.update(&(field.len() as u64).to_be_bytes());
        ctx.update(field.as_bytes());
    }
    let mut out = [0; 32];
    out.copy_from_slice(ctx.finish().as_ref());
    out
}

/// Must come from authenticated Relay identity, never client metadata.
pub struct ReplayPrincipal<'a> {
    pub owner: &'a str,
    pub key_id: &'a str,
}
/// Must come from the effective, selected upstream route. credential_revision
/// is a server-side fingerprint/epoch, not a client-supplied identifier.
pub struct ReplayRoute<'a> {
    pub channel_id: &'a str,
    pub upstream_model: &'a str,
    pub endpoint: &'a str,
    pub credential_revision: &'a str,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReplayScope(Digest);
impl ReplayScope {
    pub fn new(
        principal: ReplayPrincipal<'_>,
        route: ReplayRoute<'_>,
        session: &str,
    ) -> Result<Self, RelayError> {
        let fields = [
            principal.owner,
            principal.key_id,
            route.channel_id,
            route.upstream_model,
            route.endpoint,
            route.credential_revision,
            session,
        ];
        if fields.iter().any(|s| s.trim().is_empty() || s.len() > 4096) {
            return Err(invalid());
        }
        let mut scoped = vec!["relay/gemini-signature/v1"];
        scoped.extend(fields);
        Ok(Self(hash_fields(&scoped)))
    }
}

struct ToolBinding<'a> {
    id: &'a str,
    name: &'a str,
    input: &'a Value,
}
impl<'a> ToolBinding<'a> {
    fn from_exposed(tool: &'a Value) -> Result<Self, RelayError> {
        if tool["type"] != "tool_use" || !tool["input"].is_object() {
            return Err(invalid());
        }
        let id = tool["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(invalid)?;
        let name = tool["name"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(invalid)?;
        Ok(Self {
            id,
            name,
            input: &tool["input"],
        })
    }
    fn matches_native(&self, part: &Value) -> bool {
        let call = &part["functionCall"];
        if call["name"] != self.name || &call["args"] != self.input {
            return false;
        }
        match call.get("id") {
            Some(Value::String(id)) if !id.is_empty() => {
                id == self.id && !is_synthesized_tool_call_id(self.id)
            }
            None | Some(Value::Null) => is_synthesized_tool_call_id(self.id),
            Some(Value::String(id)) if id.is_empty() => is_synthesized_tool_call_id(self.id),
            _ => false,
        }
    }
    fn digest(&self) -> Digest {
        let args = canonical_json_string(self.input);
        hash_fields(&["relay/gemini-tool/v1", self.id, self.name, &args])
    }
}

/// Limits are supplied by the eventual trusted server configuration. Bound
/// both count and total bytes; no sliding expiry on lookup.
#[derive(Clone, Copy)]
pub struct SignatureLimits {
    pub ttl: Duration,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub max_signature_bytes: usize,
}
struct Entry {
    signature: String,
    binding: Digest,
    expires: Instant,
}
#[derive(Default)]
struct State {
    entries: HashMap<(ReplayScope, Digest), Entry>,
    bytes: usize,
}
impl State {
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, entry| entry.expires > now);
        self.bytes = self
            .entries
            .values()
            .map(|entry| entry.signature.len())
            .sum();
    }
}
/// Kept private to a server instance. No Debug/Serialize, no persistence.
pub struct GeminiSignatureStore {
    limits: SignatureLimits,
    state: Mutex<State>,
}
impl GeminiSignatureStore {
    pub fn new(limits: SignatureLimits) -> Result<Self, RelayError> {
        if limits.ttl.is_zero()
            || limits.max_entries == 0
            || limits.max_signature_bytes == 0
            || limits.max_bytes < limits.max_signature_bytes
        {
            return Err(invalid());
        }
        Ok(Self {
            limits,
            state: Mutex::new(State::default()),
        })
    }
    /// Only call with a part observed in an authenticated upstream response and
    /// the exact corresponding block emitted by the Relay. This establishes
    /// provenance, not cryptographic verification of a vendor signature.
    pub fn record_upstream(
        &self,
        scope: ReplayScope,
        part: &Value,
        exposed: &Value,
    ) -> Result<(), RelayError> {
        let binding = ToolBinding::from_exposed(exposed)?;
        if !binding.matches_native(part) {
            return Err(invalid());
        }
        let signature = part
            .get("thoughtSignature")
            .or_else(|| part.get("thought_signature"))
            .and_then(Value::as_str)
            .filter(|s| {
                !s.trim().is_empty()
                    && *s != GEMINI_SKIP_THOUGHT_SIGNATURE
                    && s.len() <= self.limits.max_signature_bytes
            })
            .ok_or_else(invalid)?;
        // Reject conflicting aliases instead of choosing one silently.
        if part.get("thoughtSignature").is_some()
            && part.get("thought_signature").is_some()
            && part["thoughtSignature"] != part["thought_signature"]
        {
            return Err(invalid());
        }
        let now = Instant::now();
        let expires = now.checked_add(self.limits.ttl).ok_or_else(invalid)?;
        let key = (scope, hash_fields(&["relay/gemini-call/v1", binding.id]));
        let digest = binding.digest();
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        state.prune(now);
        if let Some(old) = state.entries.get(&key) {
            // Idempotent duplicate observation cannot change the binding or
            // refresh TTL; conflicting call IDs fail closed.
            return if old.binding == digest && old.signature == signature {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        if state.entries.len() >= self.limits.max_entries
            || state.bytes.saturating_add(signature.len()) > self.limits.max_bytes
        {
            return Err(unavailable());
        }
        state.bytes += signature.len();
        state.entries.insert(
            key,
            Entry {
                signature: signature.to_owned(),
                binding: digest,
                expires,
            },
        );
        Ok(())
    }
    /// Optional lookup for Chat tool history. Unobserved/expired calls are
    /// left unsigned for the vendor to validate. A known ID with altered
    /// arguments must fail; never substitute another call's signature.
    pub fn restore_if_known(
        &self,
        scope: ReplayScope,
        exposed: &Value,
        part: &mut Value,
    ) -> Result<bool, RelayError> {
        let binding = ToolBinding::from_exposed(exposed)?;
        if !binding.matches_native(part)
            || part.get("thoughtSignature").is_some()
            || part.get("thought_signature").is_some()
        {
            return Err(invalid());
        }
        let key = (scope, hash_fields(&["relay/gemini-call/v1", binding.id]));
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        state.prune(Instant::now());
        let Some(entry) = state.entries.get(&key) else {
            return Ok(false);
        };
        if entry.binding != binding.digest() {
            return Err(invalid());
        }
        part.as_object_mut().ok_or_else(invalid)?.insert(
            "thoughtSignature".into(),
            Value::String(entry.signature.clone()),
        );
        Ok(true)
    }

    /// Restore only the original signature on exactly matching tool history.
    /// Never accept a client-supplied signature or the desktop skip placeholder.
    pub fn restore(
        &self,
        scope: ReplayScope,
        exposed: &Value,
        part: &mut Value,
    ) -> Result<(), RelayError> {
        let binding = ToolBinding::from_exposed(exposed)?;
        if !binding.matches_native(part)
            || part.get("thoughtSignature").is_some()
            || part.get("thought_signature").is_some()
        {
            return Err(invalid());
        }
        let key = (scope, hash_fields(&["relay/gemini-call/v1", binding.id]));
        let mut state = self.state.lock().map_err(|_| unavailable())?;
        state.prune(Instant::now());
        let entry = state
            .entries
            .get(&key)
            .filter(|e| e.binding == binding.digest())
            .ok_or_else(invalid)?;
        let object = part.as_object_mut().ok_or_else(invalid)?;
        object.insert(
            "thoughtSignature".into(),
            Value::String(entry.signature.clone()),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn scope(owner: &str, key: &str, channel: &str, session: &str) -> ReplayScope {
        ReplayScope::new(
            ReplayPrincipal { owner, key_id: key },
            ReplayRoute {
                channel_id: channel,
                upstream_model: "gemini-3-flash",
                endpoint: "https://fixture.invalid",
                credential_revision: "epoch1",
            },
            session,
        )
        .unwrap()
    }
    fn limits() -> SignatureLimits {
        SignatureLimits {
            ttl: Duration::from_secs(60),
            max_entries: 2,
            max_bytes: 64,
            max_signature_bytes: 32,
        }
    }
    fn fixture() -> (Value, Value) {
        (
            json!({"functionCall":{"name":"read","args":{"b":2,"a":1}},"thoughtSignature":"vendor-fixture-signature"}),
            json!({"type":"tool_use","id":"gemini_synth_fixture","name":"read","input":{"a":1,"b":2}}),
        )
    }
    fn clean(raw: &Value) -> Value {
        let mut part = raw.clone();
        part.as_object_mut().unwrap().remove("thoughtSignature");
        part
    }
    #[test]
    fn exact_scope_and_arguments_required() {
        let store = GeminiSignatureStore::new(limits()).unwrap();
        let (raw, tool) = fixture();
        let origin = scope("alice", "key1", "channel1", "session1");
        store.record_upstream(origin, &raw, &tool).unwrap();
        let mut part = clean(&raw);
        store.restore(origin, &tool, &mut part).unwrap();
        assert_eq!(part["thoughtSignature"], raw["thoughtSignature"]);
        for wrong in [
            scope("bob", "key1", "channel1", "session1"),
            scope("alice", "key2", "channel1", "session1"),
            scope("alice", "key1", "channel2", "session1"),
            scope("alice", "key1", "channel1", "session2"),
        ] {
            assert!(store.restore(wrong, &tool, &mut clean(&raw)).is_err());
        }
        let mut changed = tool.clone();
        changed["input"]["a"] = 99.into();
        let mut changed_part = clean(&raw);
        changed_part["functionCall"]["args"]["a"] = 99.into();
        assert!(store.restore(origin, &changed, &mut changed_part).is_err());
        assert!(store.restore(origin, &tool, &mut raw.clone()).is_err());
    }
    #[test]
    fn endpoint_model_and_credential_rotation_isolate() {
        let store = GeminiSignatureStore::new(limits()).unwrap();
        let (raw, tool) = fixture();
        let origin = scope("alice", "key1", "channel1", "session1");
        store.record_upstream(origin, &raw, &tool).unwrap();
        for (model, endpoint, epoch) in [
            ("other", "https://fixture.invalid", "epoch1"),
            ("gemini-3-flash", "https://other.invalid", "epoch1"),
            ("gemini-3-flash", "https://fixture.invalid", "epoch2"),
        ] {
            let other = ReplayScope::new(
                ReplayPrincipal {
                    owner: "alice",
                    key_id: "key1",
                },
                ReplayRoute {
                    channel_id: "channel1",
                    upstream_model: model,
                    endpoint,
                    credential_revision: epoch,
                },
                "session1",
            )
            .unwrap();
            assert!(store.restore(other, &tool, &mut clean(&raw)).is_err());
        }
    }
    #[test]
    fn reject_placeholder_conflicts_and_forged_association() {
        let store = GeminiSignatureStore::new(limits()).unwrap();
        let (raw, tool) = fixture();
        let origin = scope("alice", "key1", "channel1", "session1");
        let mut bad = raw.clone();
        bad["thoughtSignature"] = GEMINI_SKIP_THOUGHT_SIGNATURE.into();
        assert!(store.record_upstream(origin, &bad, &tool).is_err());
        bad = raw.clone();
        bad["functionCall"]["name"] = "other".into();
        assert!(store.record_upstream(origin, &bad, &tool).is_err());
        bad = raw.clone();
        bad["thought_signature"] = "different".into();
        assert!(store.record_upstream(origin, &bad, &tool).is_err());
        store.record_upstream(origin, &raw, &tool).unwrap();
        store.record_upstream(origin, &raw, &tool).unwrap();
        bad = raw.clone();
        bad["thoughtSignature"] = "different".into();
        assert!(store.record_upstream(origin, &bad, &tool).is_err());
    }
    #[test]
    fn bounded_capacity_and_expiry_without_sleep() {
        let store = GeminiSignatureStore::new(SignatureLimits {
            max_entries: 1,
            ..limits()
        })
        .unwrap();
        let (raw, tool) = fixture();
        let origin = scope("alice", "key1", "channel1", "session1");
        store.record_upstream(origin, &raw, &tool).unwrap();
        assert!(
            store
                .record_upstream(scope("bob", "key1", "channel1", "session1"), &raw, &tool)
                .is_err()
        );
        {
            let mut state = store.state.lock().unwrap();
            for entry in state.entries.values_mut() {
                entry.expires = Instant::now();
            }
        }
        assert!(store.restore(origin, &tool, &mut clean(&raw)).is_err());
        store
            .record_upstream(scope("bob", "key1", "channel1", "session1"), &raw, &tool)
            .unwrap();
    }
}
