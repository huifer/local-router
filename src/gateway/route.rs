//! Deciding who answers a request.
//!
//! A request names a model: either `provider/model` or `group/id`. The
//! router turns that name into an ordered list of *targets* — a provider, a
//! key and a model — that the gateway tries in turn until one answers.
//!
//! A name that arrives bare (`claude-sonnet-4-5`, no prefix) is resolved
//! too, when exactly one provider serves it. A gateway in front of us may
//! have stripped the prefix before forwarding — a nested gateway, one
//! local-router in front of another, does exactly that — and clients like
//! Claude Code send bare names too.

use std::collections::{BTreeMap, HashMap, HashSet};

use tokio::sync::Mutex;

use crate::config::{Config, Group, Provider, Routing};
use crate::protocol::ir::ApiError;

use super::client::Target;

/// A plan for one request: the targets to try, and why.
#[derive(Clone, Debug)]
pub struct RoutePlan {
    pub targets: Vec<Target>,
    /// The group the request went through, when it went through one.
    pub group_id: Option<String>,
    /// The group's members, in the order they will be tried.
    pub members: Vec<String>,
    /// The routing mode that produced this order.
    pub routing: Option<Routing>,
    /// A human sentence saying what happened, for the routing view.
    pub reason: String,
}

/// What the router remembers between requests.
#[derive(Default)]
struct RouterState {
    /// How many times each member was asked for.
    usage: HashMap<String, u64>,
    /// The rolling latency and failure record of each group member. This
    /// is what makes `smart` different from `usage`: a member that is fast
    /// and healthy goes first, one that has been failing drops to the back.
    stats: HashMap<String, MemberStats>,
    /// The cursor each group's rotation is at.
    rotate: HashMap<String, u64>,
    /// Which target answered which session, and when it was last heard
    /// from. Sessions age out — an agent that walks away must not cost
    /// the gateway memory forever.
    affinity: HashMap<String, (String, std::time::Instant)>,
    /// Insertion order of the affinity map, so the oldest session falls
    /// off first when the capacity is hit.
    affinity_order: std::collections::VecDeque<String>,
    /// The last route of each session, so the routing view can say what
    /// happened. The oldest session falls off when the map is full.
    traces: HashMap<String, RouteTrace>,
    order: std::collections::VecDeque<String>,
}

/// The capacity of the session-affinity map. A unique session per request
/// (a load test, a crawler) must not grow the map forever: past this many
/// sessions the oldest ones are forgotten, and after an hour of silence
/// an entry is dropped whenever the map is touched.
const AFFINITY_CAPACITY: usize = 4_096;
const AFFINITY_TTL: std::time::Duration = std::time::Duration::from_secs(3_600);

/// The route one session last took.
#[derive(Clone, serde::Serialize)]
pub struct RouteTrace {
    /// The model the caller asked for.
    pub asked: String,
    /// The targets that were in the plan, in order.
    pub plan: Vec<PlanEntry>,
    /// The target that answered, if one did.
    pub served: Option<PlanEntry>,
    /// Why the plan looks the way it does.
    pub reason: String,
    /// When the request came in, RFC 3339.
    pub at: String,
}

/// One target in a route plan, as the routing view shows it.
#[derive(Clone, serde::Serialize)]
pub struct PlanEntry {
    pub provider: String,
    pub model: String,
    pub key: String,
}

/// A rolling read on one member's health. All in milliseconds so the
/// score is an integer and ties stay deterministic.
#[derive(Default, Clone)]
struct MemberStats {
    /// Exponentially weighted latency of successful calls.
    ewma_ms: u64,
    /// Recent failures, forgiven one at a time on success.
    failures: u32,
}

impl MemberStats {
    /// Lower is better. A member we have never tried goes first (cold
    /// start needs a sample); a failure costs three seconds of score.
    fn score(&self) -> u64 {
        self.ewma_ms
            .saturating_add(u64::from(self.failures).saturating_mul(3_000))
    }
}

/// The router's memory.
#[derive(Default)]
pub struct Router {
    state: Mutex<RouterState>,
}

impl Router {
    pub fn new() -> Self {
        Router::default()
    }

    /// Record the route a session took.
    pub async fn note_trace(&self, session: &str, trace: RouteTrace) {
        let mut state = self.state.lock().await;
        if !state.traces.contains_key(session) {
            state.order.push_back(session.to_string());
            while state.order.len() > 128 {
                if let Some(oldest) = state.order.pop_front() {
                    state.traces.remove(&oldest);
                }
            }
        }
        state.traces.insert(session.to_string(), trace);
    }

    /// The route a session last took.
    pub async fn trace_of(&self, session: &str) -> Option<RouteTrace> {
        self.state.lock().await.traces.get(session).cloned()
    }

    pub async fn note_used(&self, member: &str) {
        let mut state = self.state.lock().await;
        *state.usage.entry(member.to_string()).or_insert(0) += 1;
    }

    /// Learn how one group member actually performed. Failed calls are
    /// penalised without polluting the latency average (a fast 502 is not
    /// a fast answer); successful calls refresh the EWMA and forgive one
    /// past failure.
    pub async fn note_outcome(&self, member: &str, latency_ms: u64, ok: bool) {
        let mut state = self.state.lock().await;
        let stats = state.stats.entry(member.to_string()).or_default();
        if ok {
            stats.ewma_ms = if stats.ewma_ms == 0 {
                latency_ms
            } else {
                (stats.ewma_ms.saturating_mul(7) + latency_ms) / 8
            };
            stats.failures = stats.failures.saturating_sub(1);
        } else {
            stats.failures = (stats.failures + 1).min(16);
        }
    }

    /// The health score a smart group would sort by, for tests and the
    /// routing view.
    pub async fn score_of(&self, member: &str) -> u64 {
        self.state
            .lock()
            .await
            .stats
            .get(member)
            .map(MemberStats::score)
            .unwrap_or(0)
    }

    pub async fn usage_of(&self, model: &str) -> u64 {
        self.state
            .lock()
            .await
            .usage
            .get(model)
            .copied()
            .unwrap_or(0)
    }

    pub async fn note_affinity(&self, session: &str, target_key: &str) {
        let mut state = self.state.lock().await;
        let now = std::time::Instant::now();
        if !state.affinity.contains_key(session) {
            state.affinity_order.push_back(session.to_string());
        }
        state
            .affinity
            .insert(session.to_string(), (target_key.to_string(), now));
        // Bound the map by both capacity and age. Expired entries are only
        // reclaimed on writes, which is where growth happens.
        while state.affinity.len() > AFFINITY_CAPACITY {
            let Some(oldest) = state.affinity_order.pop_front() else {
                break;
            };
            state.affinity.remove(&oldest);
        }
        state
            .affinity
            .retain(|_, (_, seen)| now.duration_since(*seen) < AFFINITY_TTL);
        let alive: std::collections::HashSet<String> = state.affinity.keys().cloned().collect();
        state.affinity_order.retain(|id| alive.contains(id));
    }

    pub async fn affinity_of(&self, session: &str) -> Option<String> {
        let mut state = self.state.lock().await;
        let (target, seen) = state.affinity.get(session)?.clone();
        if std::time::Instant::now().duration_since(seen) >= AFFINITY_TTL {
            state.affinity.remove(session);
            return None;
        }
        // A live session is refreshed, so capacity eviction keeps the
        // conversations that are actually still running.
        state.affinity.insert(
            session.to_string(),
            (target.clone(), std::time::Instant::now()),
        );
        Some(target)
    }

    /// Forget where a session last went, so the next request picks again.
    pub async fn clear_affinity(&self, session: &str) {
        let mut state = self.state.lock().await;
        state.affinity.remove(session);
        state.affinity_order.retain(|id| id != session);
    }

    /// Work out who should answer `requested`.
    ///
    /// `has_history` says the request carries conversation history (any
    /// assistant or tool turn); a turn-scoped affinity only binds while it
    /// does, so a fresh exchange picks again.
    pub async fn plan(
        &self,
        config: &Config,
        requested: &str,
        session: Option<&str>,
        has_history: bool,
    ) -> Result<RoutePlan, ApiError> {
        let requested = requested.trim();
        if let Some(group_id) = requested.strip_prefix("group/") {
            let group = config.group(group_id).ok_or_else(|| {
                ApiError::NotFound(format!("there is no group called {group_id}"))
            })?;
            return self.plan_group(config, group, session, has_history).await;
        }
        // A group may also answer to a public alias shaped like a model id
        // (`local-router/auto`), so callers can name the group the way they
        // name every other model. An explicit `provider/model` still wins
        // when that provider really serves the model.
        if let Some(group) = config.group_by_alias(requested) {
            let shadowed = Config::split_model(requested)
                .and_then(|(pid, model)| config.provider(pid).map(|p| (p, model)))
                .map(|(p, model)| p.enabled && p.models.iter().any(|m| m == model))
                .unwrap_or(false);
            if !shadowed {
                return self.plan_group(config, group, session, has_history).await;
            }
        }

        let (provider_id, model) = match Config::split_model(requested) {
            Some((provider_id, model)) => (provider_id.to_string(), model.to_string()),
            None => Self::resolve_bare_model(config, requested)?,
        };
        let provider = config.provider(&provider_id).ok_or_else(|| {
            ApiError::NotFound(format!("there is no provider called {provider_id}"))
        })?;
        if !provider.enabled {
            return Err(ApiError::BadRequest(format!(
                "the provider {provider_id} is turned off"
            )));
        }
        // A group-only provider must be reached through a routing group:
        // its models are hidden from the public catalog and cannot be
        // named directly. This is the enforcement the config field and the
        // console always advertised.
        if provider.group_only {
            return Err(ApiError::NotFound(format!(
                "the provider {provider_id} is only reachable through a routing group"
            )));
        }
        if !provider.models.iter().any(|m| m == &model) {
            return Err(ApiError::NotFound(format!(
                "the provider {provider_id} does not serve {model}"
            )));
        }
        let targets = targets_for(provider, &model, requested);
        if targets.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "the provider {provider_id} has no usable key"
            )));
        }
        let reason = format!("{provider_id} serves {model} directly");
        Ok(RoutePlan {
            targets,
            group_id: None,
            members: vec![requested.to_string()],
            routing: None,
            reason,
        })
    }

    /// A model id that arrives without a provider prefix.
    ///
    /// When exactly one enabled provider serves that name, it is the one
    /// meant. When several do, guessing would pick one at random, so the
    /// caller is asked to be specific instead.
    fn resolve_bare_model(config: &Config, id: &str) -> Result<(String, String), ApiError> {
        let mut found: Option<&str> = None;
        for provider in &config.providers {
            if !provider.enabled || provider.group_only || !provider.models.iter().any(|m| m == id)
            {
                continue;
            }
            if let Some(previous) = found {
                return Err(ApiError::BadRequest(format!(
                    "{id} is served by both {previous} and {}; use provider/model or group/id",
                    provider.id
                )));
            }
            found = Some(provider.id.as_str());
        }
        match found {
            Some(provider_id) => Ok((provider_id.to_string(), id.to_string())),
            None => Err(ApiError::BadRequest(format!(
                "{id} is not a model id; use provider/model or group/id"
            ))),
        }
    }

    async fn plan_group(
        &self,
        config: &Config,
        group: &Group,
        session: Option<&str>,
        has_history: bool,
    ) -> Result<RoutePlan, ApiError> {
        if group.models.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "the group {} has no members",
                group.id
            )));
        }

        // Expand nested groups into their members, keeping the order.
        let mut members: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for member in &group.models {
            expand_member(config, member, &mut members, &mut seen, 0);
        }
        if members.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "the group {} has no members that resolve",
                group.id
            )));
        }

        // A price ceiling is applied before ordering, so every routing
        // mode sees only members the owner is willing to pay for. A model
        // with no price on file is kept: an unknown cost is not proof of
        // an expensive one.
        if let Some(ceiling) = group.max_price.filter(|c| *c >= 0.0) {
            members.retain(|member| {
                crate::pricing::price_of(member)
                    .map(|price| price.input + price.output <= ceiling)
                    .unwrap_or(true)
            });
            if members.is_empty() {
                return Err(ApiError::BadRequest(format!(
                    "no member of the group {} costs ${ceiling:.2}/M tokens or less",
                    group.id
                )));
            }
        }

        // Order the members the way the group's routing says.
        let members = match group.routing {
            Routing::Rotate => {
                let mut state = self.state.lock().await;
                let cursor = state.rotate.entry(group.id.clone()).or_insert(0);
                let n = members.len();
                let offset = (*cursor as usize) % n;
                *cursor = cursor.wrapping_add(1);
                let mut out = members.clone();
                out.rotate_left(offset);
                out
            }
            Routing::Smart => {
                let state = self.state.lock().await;
                let mut scored: Vec<(u64, usize, String)> = members
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let health = state.stats.get(m).map(MemberStats::score).unwrap_or(0);
                        // Usage only breaks ties, so a fast member is not
                        // displaced just because it answered more often.
                        let used = state.usage.get(m).copied().unwrap_or(0);
                        (health + used.min(100), i, m.clone())
                    })
                    .collect();
                scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
                scored.into_iter().map(|(_, _, m)| m).collect()
            }
            Routing::Usage => {
                let state = self.state.lock().await;
                let mut scored: Vec<(u64, usize, String)> = members
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (state.usage.get(m).copied().unwrap_or(0), i, m.clone()))
                    .collect();
                // Least used first; the listed order breaks a tie.
                scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
                scored.into_iter().map(|(_, _, m)| m).collect()
            }
            Routing::Weight => {
                let state = self.state.lock().await;
                weighted_order(
                    &members,
                    &group.weights,
                    state.usage.get("__rotate__").copied(),
                )
            }
            Routing::Order => members,
        };

        // Build the targets, member by member.
        let mut targets: Vec<Target> = Vec::new();
        for member in &members {
            if let Some((provider_id, model)) = Config::split_model(member) {
                if let Some(provider) = config.provider(provider_id) {
                    if provider.enabled {
                        targets.extend(targets_for(provider, model, member));
                    }
                }
            }
        }
        if targets.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "no member of the group {} could be reached",
                group.id
            )));
        }

        // A conversation stays with the target that answered it. The modes:
        //   auto / session — prefer the target that answered this session;
        //   turn           — the same, but the affinity only lives for the
        //                    turn (the caller passes a fresh turn id);
        //   strict         — the session's target is the ONLY target when
        //                    one is known: no failover to other members.
        let mut reason = format!(
            "the group {} routes by {}",
            group.id,
            group.routing.as_str()
        );
        if !matches!(group.stays, crate::config::Stays::Off) {
            if let Some(session) = session {
                // A turn-scoped affinity only binds while the conversation
                // continues: a fresh exchange (no assistant or tool turns in
                // the request) picks again. Session/auto bind regardless.
                let fresh_conversation =
                    matches!(group.stays, crate::config::Stays::Turn) && !has_history;
                if fresh_conversation {
                    self.clear_affinity(session).await;
                }
                if let Some(previous) = self.affinity_of(session).await {
                    match targets.iter().position(|t| t.key_id == previous) {
                        Some(pos) => {
                            let target = targets.remove(pos);
                            if matches!(group.stays, crate::config::Stays::Strict) {
                                targets.clear();
                                targets.push(target);
                                reason.push_str("; strict: only the session's target may answer");
                            } else {
                                targets.insert(0, target);
                                reason.push_str("; the conversation stays where it was");
                            }
                        }
                        None if matches!(group.stays, crate::config::Stays::Strict) => {
                            return Err(ApiError::NotFound(format!(
                                "the session's target ({previous}) is gone; strict mode refuses to fail over"
                            )));
                        }
                        None => {}
                    }
                }
            }
        }

        Ok(RoutePlan {
            targets,
            group_id: Some(group.id.clone()),
            members,
            routing: Some(group.routing),
            reason,
        })
    }
}

/// Resolve one member into the models it stands for.
fn expand_member(
    config: &Config,
    member: &str,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 4 || !seen.insert(member.to_string()) {
        return;
    }
    if let Some(group_id) = member.strip_prefix("group/") {
        if let Some(group) = config.group(group_id) {
            for inner in &group.models {
                expand_member(config, inner, out, seen, depth + 1);
            }
        }
        return;
    }
    out.push(member.to_string());
}

/// Every key of a provider that could serve a model.
fn targets_for(provider: &Provider, model: &str, asked: &str) -> Vec<Target> {
    // A public name may be an alias for the id the vendor knows.
    let upstream_model = provider
        .model_map
        .get(model)
        .map(String::as_str)
        .unwrap_or(model)
        .to_string();
    // A provider that authenticates with a local app's session holds no
    // key: it is one target, whose secret is filled in at request time.
    if provider.uses_session() {
        return vec![Target {
            provider_id: provider.id.clone(),
            provider_name: provider.name.clone(),
            key_id: "session".to_string(),
            key_label: Some("登录态".into()),
            max_concurrency: provider.max_concurrency,
            rpm: None,
            tpm: None,
            secret: String::new(),
            model: upstream_model,
            protocol: provider.protocol,
            asked: asked.to_string(),
        }];
    }
    provider
        .enabled_keys()
        .map(|k| Target {
            provider_id: provider.id.clone(),
            provider_name: provider.name.clone(),
            key_id: k.id.clone(),
            key_label: k.label.clone(),
            max_concurrency: match k.max_concurrency {
                Some(limit) => Some(limit),
                None => provider.max_concurrency,
            },
            rpm: k.rpm,
            tpm: k.tpm,
            secret: k.key.clone(),
            model: upstream_model.clone(),
            protocol: provider.protocol,
            asked: asked.to_string(),
        })
        .collect()
}

/// A weighted interleave: `a=3` gives a three requests for every one b takes.
pub fn weighted_order(
    members: &[String],
    weights: &BTreeMap<String, u32>,
    _cursor: Option<u64>,
) -> Vec<String> {
    if weights.is_empty() {
        return members.to_vec();
    }
    let mut pools: Vec<(String, u32)> = Vec::new();
    for m in members {
        let w = weights.get(m).copied().unwrap_or(1).clamp(1, 1000);
        pools.push((m.clone(), w));
    }
    let mut out = Vec::new();
    let mut remaining: Vec<(String, u32)> = pools;
    // The smoothest interleave: always take from the pool with the most
    // remaining weight relative to the others.
    while remaining.iter().any(|(_, w)| *w > 0) {
        let total: u32 = remaining.iter().map(|(_, w)| *w).sum();
        let mut best = 0usize;
        let mut best_score = f64::MIN;
        for (i, (_, w)) in remaining.iter().enumerate() {
            if *w == 0 {
                continue;
            }
            let score = (*w as f64) / (total as f64);
            if score > best_score {
                best_score = score;
                best = i;
            }
        }
        out.push(remaining[best].0.clone());
        remaining[best].1 -= 1;
        let total: u32 = remaining.iter().map(|(_, w)| *w).sum();
        if total == 0 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn weights(pairs: &[(&str, u32)]) -> BTreeMap<String, u32> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn weighted_order_interleaves_proportionally() {
        // a=3, b=1 over one full cycle of four: three a for every one b.
        let order = weighted_order(
            &["a".into(), "b".into()],
            &weights(&[("a", 3), ("b", 1)]),
            None,
        );
        assert_eq!(order.len(), 4);
        assert_eq!(order.iter().filter(|m| *m == "a").count(), 3);
        assert_eq!(order.iter().filter(|m| *m == "b").count(), 1);
        // Never twice in a row when a plain interleave is possible.
        assert!(weighted_order(
            &["a".into(), "b".into()],
            &weights(&[("a", 2), ("b", 2)]),
            None
        )
        .windows(2)
        .all(|w| w[0] != w[1]));
    }

    #[test]
    fn weighted_order_defaults_unweighted_members_to_one() {
        let order = weighted_order(&["a".into(), "b".into()], &weights(&[("a", 5)]), None);
        assert_eq!(order.len(), 6);
        assert_eq!(order.iter().filter(|m| *m == "a").count(), 5);
        assert_eq!(order.iter().filter(|m| *m == "b").count(), 1);
    }

    #[test]
    fn weighted_order_without_weights_is_the_input_order() {
        let members = vec!["a".to_string(), "b".to_string()];
        assert_eq!(weighted_order(&members, &BTreeMap::new(), None), members);
    }

    #[test]
    fn weighted_order_ignores_zero_weight_never_loops() {
        // Every weight zero after clamping (clamped to 1, so this passes) —
        // but an empty member list must not hang.
        assert!(weighted_order(&[], &weights(&[("a", 1)]), None).is_empty());
    }

    #[test]
    fn weighted_order_weights_are_clamped_to_sane_bounds() {
        // 0 clamps to 1, 5000 clamps to 1000.
        let order = weighted_order(
            &["a".into(), "b".into()],
            &weights(&[("a", 0), ("b", 5000)]),
            None,
        );
        assert_eq!(order.len(), 1001);
        assert_eq!(order.iter().filter(|m| *m == "b").count(), 1000);
    }
}
