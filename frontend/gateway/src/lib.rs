#![forbid(unsafe_code)]
//! Internal typed query boundary. Browser holder authentication and the private
//! Unix HTTP adapter are separate responsibilities; this library provides neither.
use fabric::canonical::{Request, Response};
use fabric_client::FabricQueryClient;
use fabric_query_contract::{
    API_VERSION, ActivityBucket, Operation, QueryRequest, QueryResponse, TRANSFORM_VERSION,
};
use std::{collections::BTreeSet, time::Duration};

pub const MAX_INPUT_BYTES: usize = 262_144;
pub const MAX_OUTPUT_BYTES: usize = 262_144;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    InvalidRequest,
    Forbidden,
    BackendUnavailable,
    InvalidResponse,
}

// The canonical client currently exposes backend failures as strings. Recognize
// only the fixed cursor rejections for an Activity continuation; all other
// failures, including pressure and authentication, remain backend failures.
fn classify_backend_error(request: &QueryRequest, error: &str) -> Error {
    if matches!(request.operation, Operation::Activity { .. })
        && request.cursor.is_some()
        && matches!(
            error,
            "invalid cursor"
                | "invalid cursor signature"
                | "invalid cursor encoding"
                | "invalid engine cursor"
                | "invalid engine cursor signature"
                | "invalid engine hex"
                | "cursor expired"
                | "cursor snapshot mismatch"
                | "cursor query or scope mismatch"
        )
    {
        Error::InvalidRequest
    } else {
        Error::BackendUnavailable
    }
}

/// Provisioned independently from the browser request; it is not authentication.
pub struct QueryPolicy {
    authority: String,
    sources: BTreeSet<String>,
    activity_holder: Option<String>,
}
impl QueryPolicy {
    pub fn new(authority: String, sources: Vec<String>) -> Result<Self, Error> {
        let valid = |s: &str| !s.is_empty() && s.len() <= 256 && !s.contains('\0');
        if !valid(&authority)
            || sources.is_empty()
            || sources.len() > 32
            || sources.iter().any(|s| !valid(s))
        {
            return Err(Error::InvalidConfiguration);
        }
        let len = sources.len();
        let sources: BTreeSet<_> = sources.into_iter().collect();
        if sources.len() != len {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            authority,
            sources,
            activity_holder: None,
        })
    }

    /// Provision one holder whose separately authenticated proxy exclusively
    /// owns this socket. The operator must ensure sources are not shared across
    /// tenants with different rights; holder identity is never read from HTTP.
    pub fn for_activity(
        authority: String,
        sources: Vec<String>,
        holder: String,
    ) -> Result<Self, Error> {
        if holder.is_empty()
            || holder.len() > 128
            || !holder
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        {
            return Err(Error::InvalidConfiguration);
        }
        let mut policy = Self::new(authority, sources)?;
        policy.activity_holder = Some(holder);
        Ok(policy)
    }

    /// Strictly decode a bounded request before consulting the canonical backend.
    pub fn authorize(&self, bytes: &[u8]) -> Result<QueryRequest, Error> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(Error::InvalidRequest);
        }
        let mut q: QueryRequest =
            serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)?;
        q.validate().map_err(|_| Error::InvalidRequest)?;
        if q.authority.as_deref() != Some(&self.authority)
            || !(matches!(q.operation, Operation::ListRuns | Operation::RunSummary)
                || matches!(q.operation, Operation::Activity { .. })
                    && self.activity_holder.is_some())
            || q.scope.iter().any(|s| !self.sources.contains(s))
            || q.budgets.output_bytes as usize > MAX_OUTPUT_BYTES
        {
            return Err(Error::Forbidden);
        }
        q.scope.sort();
        if q.scope.windows(2).any(|pair| pair[0] == pair[1])
            || (matches!(q.operation, Operation::RunSummary) && q.filter.run.is_none())
        {
            return Err(Error::InvalidRequest);
        }
        if let Operation::Activity { bucket_ns } = q.operation {
            let (Some(start), Some(end)) = (q.filter.start_ns, q.filter.end_ns) else {
                return Err(Error::InvalidRequest);
            };
            if q.filter.run.is_some()
                || q.filter.resource.is_some()
                || bucket_ns < 1_000_000_000
                || end
                    .checked_sub(start)
                    .is_none_or(|span| span == 0 || span > 86_400_000_000_000)
                || (end - 1) / bucket_ns - start / bucket_ns + 1 > 1024
                || (!q.snapshot.is_empty() && q.snapshot.len() != q.scope.len())
                || (q.cursor.is_some() && q.snapshot.len() != q.scope.len())
                || q.cursor.as_ref().is_some_and(String::is_empty)
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(q)
    }

    /// Authenticated canonical exchange; the caller must establish an independently
    /// authenticated session and hold its resource permit through response cleanup.
    pub async fn authorize_and_query(
        &self,
        client: &FabricQueryClient,
        bytes: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let q = self.authorize(bytes)?;
        let timeout = Duration::from_millis(u64::from(q.budgets.timeout_ms));
        let result = tokio::time::timeout(
            timeout,
            client.exchange_direct(Request::Query { request: q.clone() }),
        )
        .await
        .map_err(|_| Error::BackendUnavailable)?
        .map_err(|error| classify_backend_error(&q, &error))?;
        let Response::Query { response } = result else {
            return Err(Error::InvalidResponse);
        };
        self.validate_response(&q, response)
    }

    fn validate_response(
        &self,
        q: &QueryRequest,
        response: QueryResponse,
    ) -> Result<Vec<u8>, Error> {
        let c = &response.coverage;
        let snapshot_matches = if q.snapshot.is_empty() {
            c.snapshot.len() == q.scope.len() && q.scope.iter().all(|s| c.snapshot.contains_key(s))
        } else {
            c.snapshot == q.snapshot
        };
        if response.version != API_VERSION
            || c.transform != TRANSFORM_VERSION
            || c.canonical_authority != self.authority
            || c.scope != q.scope
            || !snapshot_matches
            || c.canonical_frontier
                .keys()
                .chain(c.projection.frontiers.keys())
                .any(|s| !q.scope.contains(s))
            || c.complete == c.truncated
            || c.truncated != response.next_cursor.is_some()
            || response.rows.len() > q.budgets.rows as usize
            || (matches!(q.operation, Operation::RunSummary) && response.rows.len() > 1)
        {
            return Err(Error::InvalidResponse);
        }
        if let Operation::Activity { bucket_ns } = q.operation {
            if response
                .next_cursor
                .as_ref()
                .is_some_and(|cursor| cursor.is_empty() || cursor.len() > MAX_INPUT_BYTES)
            {
                return Err(Error::InvalidResponse);
            }
            let start = q.filter.start_ns.ok_or(Error::InvalidResponse)?;
            let end = q.filter.end_ns.ok_or(Error::InvalidResponse)?;
            let low = start / bucket_ns;
            let high = (end - 1) / bucket_ns;
            let mut previous = None;
            for row in &response.rows {
                let bucket: ActivityBucket =
                    serde_json::from_value(row.clone()).map_err(|_| Error::InvalidResponse)?;
                if serde_json::to_value(&bucket).map_err(|_| Error::InvalidResponse)? != *row {
                    return Err(Error::InvalidResponse);
                }
                let value = bucket.bucket_start_ns;
                if !value.is_multiple_of(bucket_ns)
                    || value / bucket_ns < low
                    || value / bucket_ns > high
                    || previous.is_some_and(|old| value <= old)
                {
                    return Err(Error::InvalidResponse);
                }
                previous = Some(value);
            }
        }
        let bytes = serde_json::to_vec(&response).map_err(|_| Error::InvalidResponse)?;
        if bytes.len() > MAX_OUTPUT_BYTES || bytes.len() > q.budgets.output_bytes as usize {
            return Err(Error::InvalidResponse);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> QueryPolicy {
        QueryPolicy::new("auth-1".into(), vec!["alpha".into()]).unwrap()
    }
    fn request() -> Vec<u8> {
        include_bytes!("../../fixtures/request.json").to_vec()
    }
    fn response() -> QueryResponse {
        serde_json::from_slice(include_bytes!("../../fixtures/first.json")).unwrap()
    }
    fn activity_request() -> QueryRequest {
        let mut q: QueryRequest = serde_json::from_slice(&request()).unwrap();
        q.operation = Operation::Activity {
            bucket_ns: 1_000_000_000,
        };
        q.filter.start_ns = Some(1_000_000_000);
        q.filter.end_ns = Some(3_000_000_000);
        q
    }
    fn activity_policy() -> QueryPolicy {
        QueryPolicy::for_activity("auth-1".into(), vec!["alpha".into()], "holder-1".into()).unwrap()
    }
    fn allowed(p: &QueryPolicy, q: &QueryRequest) -> Result<QueryRequest, Error> {
        p.authorize(&serde_json::to_vec(q).unwrap())
    }
    #[test]
    fn only_known_activity_continuation_cursor_errors_become_bad_requests() {
        let mut q = activity_request();
        q.cursor = Some("cursor".into());
        for error in [
            "invalid cursor",
            "invalid cursor signature",
            "invalid cursor encoding",
            "invalid engine cursor",
            "invalid engine cursor signature",
            "invalid engine hex",
            "cursor expired",
            "cursor snapshot mismatch",
            "cursor query or scope mismatch",
        ] {
            assert_eq!(classify_backend_error(&q, error), Error::InvalidRequest);
        }
        for error in [
            "analytical work deferred by resource pressure",
            "credential denied",
            "fabric-server direct timeout",
            "other cursor failure",
        ] {
            assert_eq!(classify_backend_error(&q, error), Error::BackendUnavailable);
        }
        q.cursor = None;
        assert_eq!(
            classify_backend_error(&q, "cursor snapshot mismatch"),
            Error::BackendUnavailable
        );
        q.operation = Operation::ListRuns;
        q.cursor = Some("cursor".into());
        assert_eq!(
            classify_backend_error(&q, "cursor snapshot mismatch"),
            Error::BackendUnavailable
        );
    }
    #[test]
    fn activity_requires_explicit_holder_and_bounded_fixed_scope() {
        let q = activity_request();
        assert_eq!(allowed(&policy(), &q), Err(Error::Forbidden));
        assert!(
            QueryPolicy::for_activity("auth-1".into(), vec!["alpha".into()], "".into()).is_err()
        );
        let p = activity_policy();
        assert!(allowed(&p, &q).is_ok());
        let mut v = q.clone();
        v.authority = Some("other".into());
        assert_eq!(allowed(&p, &v), Err(Error::Forbidden));
        v = q.clone();
        v.scope = vec!["other".into()];
        assert_eq!(allowed(&p, &v), Err(Error::Forbidden));
        v = q.clone();
        v.filter.end_ns = None;
        assert_eq!(allowed(&p, &v), Err(Error::InvalidRequest));
        v = q.clone();
        v.filter.end_ns = Some(1_000_000_000 + 86_400_000_000_001);
        assert_eq!(allowed(&p, &v), Err(Error::InvalidRequest));
        v = q.clone();
        v.operation = Operation::Activity {
            bucket_ns: 999_999_999,
        };
        assert_eq!(allowed(&p, &v), Err(Error::InvalidRequest));
        v = q.clone();
        v.filter.start_ns = Some(1);
        v.filter.end_ns = Some(1_024_000_000_001);
        assert_eq!(allowed(&p, &v), Err(Error::InvalidRequest));
        v = q.clone();
        v.cursor = Some("opaque".into());
        assert_eq!(allowed(&p, &v), Err(Error::InvalidRequest));
        v.snapshot.insert("alpha".into(), 3);
        assert!(allowed(&p, &v).is_ok());
    }
    #[test]
    fn activity_response_checks_typed_aligned_order_and_fixed_snapshot() {
        let p = activity_policy();
        let mut q = activity_request();
        let mut r = response();
        r.rows = vec![
            serde_json::json!({"bucket_start_ns":"1000000000","count":"1","errors":"0","cancelled":"0","duration_count":"1","min_ns":"5","max_ns":"5","sum_ns":"5","mean_ns":{"numerator":"5","denominator":"1"}}),
        ];
        assert!(p.validate_response(&q, r.clone()).is_ok());
        let mut bad = r.clone();
        bad.rows[0]["bucket_start_ns"] = "1000000001".into();
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.rows.push(bad.rows[0].clone());
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.rows[0]["count"] = "not-a-number".into();
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.rows[0]["raw"] = serde_json::json!({"secret":"not-an-aggregate"});
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.rows[0]["mean_ns"]["extra"] = serde_json::json!({"identity":"not-an-aggregate"});
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.next_cursor = Some(String::new());
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.next_cursor = Some("x".repeat(MAX_INPUT_BYTES + 1));
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.coverage
            .projection
            .frontiers
            .insert("outside".into(), 1);
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        let mut bad = r.clone();
        bad.coverage.canonical_frontier.insert("outside".into(), 1);
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        q.snapshot.insert("alpha".into(), 4);
        assert_eq!(p.validate_response(&q, r), Err(Error::InvalidResponse));
    }

    #[test]
    fn rejects_outside_scope_authority_and_size() {
        let p = policy();
        let q = p.authorize(&request()).unwrap();
        let mut changed = q.clone();
        changed.scope = vec!["other".into()];
        assert_eq!(
            p.authorize(&serde_json::to_vec(&changed).unwrap()),
            Err(Error::Forbidden)
        );
        changed = q;
        changed.authority = Some("other".into());
        assert_eq!(
            p.authorize(&serde_json::to_vec(&changed).unwrap()),
            Err(Error::Forbidden)
        );
        assert_eq!(
            p.authorize(&vec![b' '; MAX_INPUT_BYTES + 1]),
            Err(Error::InvalidRequest)
        );
    }
    #[test]
    fn rejects_wrong_response_scope_and_snapshot() {
        let p = policy();
        let mut q = p.authorize(&request()).unwrap();
        let good = response();
        assert!(p.validate_response(&q, good.clone()).is_ok());
        let mut bad = good.clone();
        bad.coverage.canonical_authority = "other".into();
        assert_eq!(p.validate_response(&q, bad), Err(Error::InvalidResponse));
        q.snapshot.insert("alpha".into(), 4);
        assert_eq!(p.validate_response(&q, good), Err(Error::InvalidResponse));
    }
}
