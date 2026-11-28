use std::collections::{HashMap, HashSet, VecDeque};

use crate::error::CuaError;
use crate::protocol::{DshCallIdentity, DshCallProof};

pub(crate) const DSH_CALL_ISSUED_AT_WINDOW_MS: i64 = 5 * 60 * 1000;
pub(crate) const MAX_USED_DSH_NONCES: usize = 4096;

/// Verifies the core-owned half of a DSH call proof.
///
/// The broker validates identity shape, freshness, connection scope, full
/// identity reuse, and nonce replay itself. The second argument is the exact
/// upstream MCP tool name (`tools/call.params.name`) covered by the signed MAC.
pub type DshCallProofVerifier = dyn Fn(&DshCallProof, &str) -> bool + Send + Sync;

#[derive(Debug, Clone)]
struct UsedNonce {
    identity: DshCallIdentity,
    expires_at_unix_ms: i64,
}

/// Process-lifetime replay cache for scoped DSH proofs.
///
/// Security posture is fail-closed: valid entries are pruned only after the
/// proof freshness bound, the cache rejects a new proof when 4096 valid entries
/// remain, and wall-clock regression poisons proof admission until the clock
/// catches up.
#[derive(Default)]
pub(crate) struct ProofReplayCache {
    used_nonces: HashMap<String, UsedNonce>,
    nonce_order: VecDeque<String>,
    used_identities: HashSet<DshCallIdentity>,
    last_now_unix_ms: Option<u64>,
}

impl std::fmt::Debug for ProofReplayCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProofReplayCache")
            .field("valid_nonce_count", &self.used_nonces.len())
            .field("queued_nonce_count", &self.nonce_order.len())
            .field("used_identity_count", &self.used_identities.len())
            .field("last_now_unix_ms", &self.last_now_unix_ms)
            .finish_non_exhaustive()
    }
}

impl ProofReplayCache {
    pub(crate) fn admit(&mut self, proof: &DshCallProof, now_unix_ms: u64) -> Result<(), CuaError> {
        if self
            .last_now_unix_ms
            .is_some_and(|last_now| now_unix_ms < last_now)
        {
            return Err(CuaError::protocol_mismatch(
                "dsh call proof clock moved backwards",
            ));
        }
        self.last_now_unix_ms = Some(
            self.last_now_unix_ms
                .map_or(now_unix_ms, |last_now| last_now.max(now_unix_ms)),
        );
        self.prune_expired(now_unix_ms);

        if self.used_identities.contains(&proof.identity) {
            return Err(CuaError::busy(
                "dsh call identity was already used for an earlier action",
            ));
        }
        if self.used_nonces.contains_key(&proof.nonce) {
            return Err(CuaError::busy("dsh call proof nonce was already used"));
        }
        if self.used_nonces.len() >= MAX_USED_DSH_NONCES {
            return Err(CuaError::busy(
                "dsh call proof nonce cache is full of valid entries",
            ));
        }

        let expires_at_unix_ms = proof
            .issued_at_unix_ms
            .saturating_add(DSH_CALL_ISSUED_AT_WINDOW_MS);
        self.used_nonces.insert(
            proof.nonce.clone(),
            UsedNonce {
                identity: proof.identity.clone(),
                expires_at_unix_ms,
            },
        );
        self.nonce_order.push_back(proof.nonce.clone());
        self.used_identities.insert(proof.identity.clone());
        Ok(())
    }

    fn prune_expired(&mut self, now_unix_ms: u64) {
        let now = i64::try_from(now_unix_ms).unwrap_or(i64::MAX);
        while let Some(nonce) = self.nonce_order.front() {
            let Some(entry) = self.used_nonces.get(nonce) else {
                self.nonce_order.pop_front();
                continue;
            };
            if now <= entry.expires_at_unix_ms {
                break;
            }
            let identity = entry.identity.clone();
            let nonce = self.nonce_order.pop_front().expect("front checked above");
            self.used_nonces.remove(&nonce);
            self.used_identities.remove(&identity);
        }
    }
}

pub(crate) fn validate_scoped_proof(
    proof: &DshCallProof,
    now_unix_ms: u64,
) -> Result<(), CuaError> {
    if proof.identity.session_id.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "dsh call identity requires a non-empty sessionId",
        ));
    }
    if proof.identity.turn == 0 {
        return Err(CuaError::protocol_mismatch(
            "dsh call identity turn must be positive",
        ));
    }
    if proof.identity.call_id.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "dsh call identity requires a non-empty callId",
        ));
    }
    if proof.identity.root_call_id.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "dsh call identity requires a non-empty rootCallId",
        ));
    }
    if proof.nonce.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "dsh call proof requires a non-empty nonce",
        ));
    }
    if proof.mac.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "dsh call proof requires a non-empty mac",
        ));
    }
    if proof.issued_at_unix_ms <= 0 {
        return Err(CuaError::protocol_mismatch(
            "dsh call proof issuedAtUnixMs must be a positive epoch millisecond",
        ));
    }
    let now = i64::try_from(now_unix_ms).unwrap_or(i64::MAX);
    if proof.issued_at_unix_ms.abs_diff(now) > DSH_CALL_ISSUED_AT_WINDOW_MS as u64 {
        return Err(CuaError::protocol_mismatch(
            "dsh call proof issuedAtUnixMs is outside the accepted window",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CuaErrorCode;

    fn proof(nonce: String, identity: DshCallIdentity, issued_at_unix_ms: i64) -> DshCallProof {
        DshCallProof {
            identity,
            issued_at_unix_ms,
            nonce,
            mac: "valid-mac".to_string(),
        }
    }

    fn identity(call_id: usize) -> DshCallIdentity {
        DshCallIdentity {
            session_id: "dsh-session".to_string(),
            turn: 1,
            call_id: format!("call-{call_id}"),
            root_call_id: "root".to_string(),
        }
    }

    #[test]
    fn cache_fails_closed_while_valid_nonces_fill_it() {
        let mut cache = ProofReplayCache::default();
        let now = 1_700_000_000_000u64;
        for index in 0..MAX_USED_DSH_NONCES {
            cache
                .admit(
                    &proof(format!("nonce-{index}"), identity(index), now as i64),
                    now,
                )
                .unwrap();
        }
        let error = cache
            .admit(
                &proof(
                    "nonce-overflow".to_string(),
                    identity(MAX_USED_DSH_NONCES),
                    now as i64,
                ),
                now,
            )
            .expect_err("full valid cache must fail closed");
        assert_eq!(error.code, CuaErrorCode::Busy);

        let exact_boundary = now + DSH_CALL_ISSUED_AT_WINDOW_MS as u64;
        let boundary_error = cache
            .admit(
                &proof(
                    "nonce-boundary".to_string(),
                    identity(MAX_USED_DSH_NONCES + 1),
                    exact_boundary as i64,
                ),
                exact_boundary,
            )
            .expect_err("entries remain valid at the exact freshness boundary");
        assert_eq!(boundary_error.code, CuaErrorCode::Busy);

        let later = now + DSH_CALL_ISSUED_AT_WINDOW_MS as u64 + 1;
        cache
            .admit(
                &proof(
                    "nonce-after-expiry".to_string(),
                    identity(9999),
                    later as i64,
                ),
                later,
            )
            .expect("expired entries may be pruned after the freshness bound");
    }

    #[test]
    fn cache_rejects_reused_identity_and_clock_regression() {
        let mut cache = ProofReplayCache::default();
        let now = 1_700_000_000_000u64;
        cache
            .admit(&proof("nonce-1".to_string(), identity(1), now as i64), now)
            .unwrap();
        let reused = cache
            .admit(&proof("nonce-2".to_string(), identity(1), now as i64), now)
            .expect_err("a fresh nonce must not re-target a used identity");
        assert_eq!(reused.code, CuaErrorCode::Busy);

        let backwards = cache
            .admit(
                &proof("nonce-3".to_string(), identity(3), (now - 1) as i64),
                now - 1,
            )
            .expect_err("wall-clock regression must fail closed");
        assert_eq!(backwards.code, CuaErrorCode::ProtocolMismatch);
    }
}
