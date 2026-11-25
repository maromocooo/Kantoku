//! Context graph: projects, design decisions, glossary terms and Daihon
//! scenarios (parents and togaki) with the relations between them.
//!
//! Node ids are derived from stable record ids, so rebuilding the graph after
//! any update yields the same id for the same entity — no duplicates, and
//! edges never point at a node that is not in the graph.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::daihon::{DaihonClient, DaihonSnapshot, SnapshotMode};
use crate::memory::{
    contains_word, normalize_text, Decision, GlossaryTerm, MemoryError, MemoryStore, Project,
};

#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("daihon snapshot refers to unknown project id {0}")]
    UnknownProject(String),
}

pub type Result<T> = std::result::Result<T, GraphError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Project,
    Decision,
    Term,
    DaihonScenario,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// Decision / term / scenario → its project.
    BelongsTo,
    /// Parent scenario → togaki.
    ParentOf,
    /// Text of the source mentions the target (term, scenario id).
    References,
    /// Decision / term was informed by a scenario (`source_ref = scenario:<id>`).
    InformedBy,
    /// Record was derived from another record (`source_ref = decision:<id>`,
    /// or a term extracted from the same message as a decision).
    DerivedFrom,
}

impl EdgeKind {
    fn slug(self) -> &'static str {
        match self {
            EdgeKind::BelongsTo => "belongs_to",
            EdgeKind::ParentOf => "parent_of",
            EdgeKind::References => "references",
            EdgeKind::InformedBy => "informed_by",
            EdgeKind::DerivedFrom => "derived_from",
        }
    }

    pub fn from_relation(relation: &str) -> Option<Self> {
        Some(match relation {
            "belongs_to" => EdgeKind::BelongsTo,
            "parent_of" => EdgeKind::ParentOf,
            "references" => EdgeKind::References,
            "informed_by" => EdgeKind::InformedBy,
            "derived_from" => EdgeKind::DerivedFrom,
            _ => return None,
        })
    }
}

/// How an edge came to exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeOrigin {
    /// Ownership / hierarchy present in the data itself.
    Structural,
    /// Recorded explicitly in the `graph_links` table.
    Explicit,
    /// Inferred from text mentions or shared provenance.
    Inferred,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    pub project_id: Option<String>,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub origin: EdgeOrigin,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextGraph {
    /// Sorted by id.
    pub nodes: Vec<GraphNode>,
    /// Sorted by id.
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Neighbor {
    pub node: GraphNode,
    pub edge: GraphEdge,
    pub direction: Direction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphFilter {
    pub kinds: Option<Vec<NodeKind>>,
    pub project_ids: Option<Vec<String>>,
    pub keyword: Option<String>,
    /// With a keyword: also keep direct neighbours of the matches.
    pub include_neighbors: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphStats {
    pub nodes: usize,
    pub edges: usize,
    pub by_kind: BTreeMap<String, usize>,
}

// ---------------------------------------------------------------------------
// Deterministic ids
// ---------------------------------------------------------------------------

pub fn project_node_id(project_id: &str) -> String {
    format!("project:{project_id}")
}

pub fn decision_node_id(decision_id: &str) -> String {
    format!("decision:{decision_id}")
}

pub fn term_node_id(term_id: &str) -> String {
    format!("term:{term_id}")
}

/// Scenario ids are only unique within a project, so the project is part of the id.
pub fn scenario_node_id(project_id: &str, scenario_id: &str) -> String {
    format!("scenario:{project_id}:{scenario_id}")
}

pub fn edge_id(kind: EdgeKind, source: &str, target: &str) -> String {
    format!("{}:{source}->{target}", kind.slug())
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Builder {
    nodes: BTreeMap<String, GraphNode>,
    edges: BTreeMap<String, GraphEdge>,
}

impl Builder {
    fn node(&mut self, node: GraphNode) {
        self.nodes.entry(node.id.clone()).or_insert(node);
    }

    /// Add an edge if both endpoints exist; the first origin recorded wins.
    fn edge(&mut self, kind: EdgeKind, source: &str, target: &str, origin: EdgeOrigin) -> bool {
        if source == target || !self.nodes.contains_key(source) || !self.nodes.contains_key(target)
        {
            return false;
        }
        let id = edge_id(kind, source, target);
        self.edges.entry(id.clone()).or_insert(GraphEdge {
            id,
            source: source.to_string(),
            target: target.to_string(),
            kind,
            origin,
        });
        true
    }

    fn finish(self) -> ContextGraph {
        ContextGraph {
            nodes: self.nodes.into_values().collect(),
            edges: self.edges.into_values().collect(),
        }
    }
}

fn meta(pairs: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    pairs
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

fn project_node(p: &Project) -> GraphNode {
    GraphNode {
        id: project_node_id(&p.id),
        kind: NodeKind::Project,
        label: p.name.clone(),
        project_id: Some(p.id.clone()),
        metadata: meta(vec![
            ("name", json!(p.name)),
            ("root_path", json!(p.root_path)),
            ("description", json!(p.description)),
            ("updated_at", json!(p.updated_at)),
        ]),
    }
}

fn decision_node(d: &Decision, project_name: &str) -> GraphNode {
    GraphNode {
        id: decision_node_id(&d.id),
        kind: NodeKind::Decision,
        label: d.title.clone(),
        project_id: Some(d.project_id.clone()),
        metadata: meta(vec![
            ("project_name", json!(project_name)),
            ("conclusion", json!(d.conclusion)),
            ("rationale", json!(d.rationale)),
            ("tradeoffs", json!(d.tradeoffs)),
            ("session_id", json!(d.session_id)),
            ("source_ref", json!(d.source_ref)),
            ("created_at", json!(d.created_at)),
        ]),
    }
}

fn term_node(t: &GlossaryTerm, project_name: &str) -> GraphNode {
    GraphNode {
        id: term_node_id(&t.id),
        kind: NodeKind::Term,
        label: t.term.clone(),
        project_id: Some(t.project_id.clone()),
        metadata: meta(vec![
            ("project_name", json!(project_name)),
            ("meaning", json!(t.meaning)),
            ("context", json!(t.context)),
            ("session_id", json!(t.session_id)),
            ("source_ref", json!(t.source_ref)),
            ("updated_at", json!(t.updated_at)),
        ]),
    }
}

fn scenario_node(project_id: &str, project_name: &str, s: &crate::daihon::ScenarioState) -> GraphNode {
    let drift = s.drift.as_ref();
    GraphNode {
        id: scenario_node_id(project_id, &s.id),
        kind: NodeKind::DaihonScenario,
        label: s.title.clone(),
        project_id: Some(project_id.to_string()),
        metadata: meta(vec![
            ("project_name", json!(project_name)),
            ("scenario_id", json!(s.id)),
            ("is_togaki", json!(s.is_togaki())),
            ("parent", json!(s.parent)),
            ("blocked_by_parent", json!(s.blocked_by_parent)),
            ("status", json!(s.status)),
            ("priority", json!(s.priority)),
            ("passed_steps", json!(s.passed_steps)),
            ("total_steps", json!(s.total_steps)),
            ("stopped_step", json!(s.stopped_step)),
            (
                "stopped_step_title",
                json!(s.stopped_step.and_then(|n| s.step(n)).map(|st| st.title.clone())),
            ),
            ("failed_check", json!(s.failed_check)),
            (
                "failed_check_text",
                json!(s.failed_check_item().map(|c| c.description.clone())),
            ),
            ("is_drifting", json!(s.is_drifting())),
            (
                "consecutive_same_stop",
                json!(drift.map(|d| d.consecutive_same_stop).unwrap_or(0)),
            ),
            ("summary", json!(s.summary)),
            ("path", json!(s.path)),
            ("last_checked_at", json!(s.last_checked_at)),
        ]),
    }
}

/// Parse `kind:<id>` provenance strings.
fn parse_source_ref(source_ref: &str) -> Option<(&str, &str)> {
    let (kind, id) = source_ref.split_once(':')?;
    let id = id.trim();
    (!id.is_empty()).then_some((kind.trim(), id))
}

/// Build the graph from the memory store plus per-project Daihon snapshots
/// (`(project_id, snapshot)`; the project must exist in the store).
pub fn build_context_graph(
    store: &MemoryStore,
    daihon: &[ProjectSnapshot],
) -> Result<ContextGraph> {
    let projects = store.list_projects()?;
    let names: HashMap<&str, &str> = projects
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    for (pid, _) in daihon {
        if !names.contains_key(pid.as_str()) {
            return Err(GraphError::UnknownProject(pid.clone()));
        }
    }
    let decisions = store.list_all_decisions()?;
    let terms = store.list_all_terms()?;
    let mut b = Builder::default();

    // -- nodes --
    for p in &projects {
        b.node(project_node(p));
    }
    for d in &decisions {
        b.node(decision_node(d, names[d.project_id.as_str()]));
    }
    for t in &terms {
        b.node(term_node(t, names[t.project_id.as_str()]));
    }
    for (pid, snap) in daihon {
        for s in &snap.scenarios {
            b.node(scenario_node(pid, names[pid.as_str()], s));
        }
    }

    // -- structural edges --
    let pnode = |pid: &str| project_node_id(pid);
    for d in &decisions {
        b.edge(EdgeKind::BelongsTo, &decision_node_id(&d.id), &pnode(&d.project_id), EdgeOrigin::Structural);
    }
    for t in &terms {
        b.edge(EdgeKind::BelongsTo, &term_node_id(&t.id), &pnode(&t.project_id), EdgeOrigin::Structural);
    }
    for (pid, snap) in daihon {
        for s in &snap.scenarios {
            let sid = scenario_node_id(pid, &s.id);
            b.edge(EdgeKind::BelongsTo, &sid, &pnode(pid), EdgeOrigin::Structural);
            if let Some(parent) = &s.parent {
                b.edge(EdgeKind::ParentOf, &scenario_node_id(pid, parent), &sid, EdgeOrigin::Structural);
            }
        }
    }

    // -- explicit links --
    for link in store.list_graph_links()? {
        if let Some(kind) = EdgeKind::from_relation(&link.relation) {
            b.edge(kind, &link.from_node, &link.to_node, EdgeOrigin::Explicit);
        }
    }

    // -- inferred: provenance --
    let decision_ids: HashSet<&str> = decisions.iter().map(|d| d.id.as_str()).collect();
    let term_ids: HashSet<&str> = terms.iter().map(|t| t.id.as_str()).collect();
    let provenance_target = |project_id: &str, source_ref: &str| -> Option<(EdgeKind, String)> {
        let (kind, id) = parse_source_ref(source_ref)?;
        match kind {
            "scenario" | "daihon" => Some((EdgeKind::InformedBy, scenario_node_id(project_id, id))),
            "decision" | "decisions" if decision_ids.contains(id) => {
                Some((EdgeKind::DerivedFrom, decision_node_id(id)))
            }
            "term" | "glossary_terms" if term_ids.contains(id) => {
                Some((EdgeKind::DerivedFrom, term_node_id(id)))
            }
            _ => None,
        }
    };
    let mut decisions_by_message: HashMap<&str, Vec<&Decision>> = HashMap::new();
    for d in &decisions {
        if let Some(src) = d.source_ref.as_deref() {
            if let Some((kind, target)) = provenance_target(&d.project_id, src) {
                b.edge(kind, &decision_node_id(&d.id), &target, EdgeOrigin::Inferred);
            }
            if src.starts_with("message:") {
                decisions_by_message.entry(src).or_default().push(d);
            }
        }
    }
    for t in &terms {
        let Some(src) = t.source_ref.as_deref() else { continue };
        if let Some((kind, target)) = provenance_target(&t.project_id, src) {
            b.edge(kind, &term_node_id(&t.id), &target, EdgeOrigin::Inferred);
        }
        // A term defined in the same message as a decision came out of that decision.
        for d in decisions_by_message.get(src).into_iter().flatten() {
            if d.project_id == t.project_id {
                b.edge(EdgeKind::DerivedFrom, &term_node_id(&t.id), &decision_node_id(&d.id), EdgeOrigin::Inferred);
            }
        }
    }

    // -- inferred: text mentions (same project only, to avoid false cross-project links) --
    let mut terms_by_project: HashMap<&str, Vec<(String, String)>> = HashMap::new();
    for t in &terms {
        let norm = normalize_text(t.term.trim());
        if norm.chars().count() >= 2 {
            terms_by_project
                .entry(t.project_id.as_str())
                .or_default()
                .push((norm, term_node_id(&t.id)));
        }
    }
    let mut scenario_ids_by_project: HashMap<&str, Vec<(String, String)>> = HashMap::new();
    for (pid, snap) in daihon {
        for s in &snap.scenarios {
            scenario_ids_by_project
                .entry(pid.as_str())
                .or_default()
                .push((normalize_text(&s.id), scenario_node_id(pid, &s.id)));
        }
    }
    for d in &decisions {
        let text = normalize_text(&format!(
            "{}\n{}\n{}\n{}",
            d.title,
            d.conclusion,
            d.rationale.as_deref().unwrap_or(""),
            d.tradeoffs.as_deref().unwrap_or("")
        ));
        let src = decision_node_id(&d.id);
        for (needle, target) in terms_by_project.get(d.project_id.as_str()).into_iter().flatten() {
            if contains_word(&text, needle) {
                b.edge(EdgeKind::References, &src, target, EdgeOrigin::Inferred);
            }
        }
        for (needle, target) in scenario_ids_by_project.get(d.project_id.as_str()).into_iter().flatten() {
            if contains_word(&text, needle) {
                b.edge(EdgeKind::References, &src, target, EdgeOrigin::Inferred);
            }
        }
    }
    for (pid, snap) in daihon {
        for s in &snap.scenarios {
            let text = normalize_text(&format!("{}\n{}", s.title, s.summary.as_deref().unwrap_or("")));
            let src = scenario_node_id(pid, &s.id);
            for (needle, target) in terms_by_project.get(pid.as_str()).into_iter().flatten() {
                if contains_word(&text, needle) {
                    b.edge(EdgeKind::References, &src, target, EdgeOrigin::Inferred);
                }
            }
        }
    }
    for t in &terms {
        // Term definitions that mention another term of the same project.
        let text = normalize_text(&format!("{}\n{}", t.meaning, t.context.as_deref().unwrap_or("")));
        let src = term_node_id(&t.id);
        for (needle, target) in terms_by_project.get(t.project_id.as_str()).into_iter().flatten() {
            if *target != src && contains_word(&text, needle) {
                b.edge(EdgeKind::References, &src, target, EdgeOrigin::Inferred);
            }
        }
    }

    Ok(b.finish())
}

/// `(project_id, snapshot)` pair consumed by [`build_context_graph`].
pub type ProjectSnapshot = (String, DaihonSnapshot);
/// `(project_id, error message)` for projects whose snapshot failed.
pub type SnapshotFailure = (String, String);

/// Load a Daihon snapshot for every project that has a `root_path` with a
/// `scenarios/` directory or `.daihon.toml`. Projects whose snapshot fails
/// are reported in the second vector instead of aborting the whole graph.
pub fn load_project_snapshots(
    store: &MemoryStore,
    mode: SnapshotMode,
) -> Result<(Vec<ProjectSnapshot>, Vec<SnapshotFailure>)> {
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for p in store.list_projects()? {
        let Some(root) = p.root_path.as_deref() else { continue };
        let root = std::path::Path::new(root);
        if !root.join(".daihon.toml").is_file() && !root.join("scenarios").is_dir() {
            continue;
        }
        match DaihonClient::new(root).with_mode(mode).snapshot() {
            Ok(snap) => ok.push((p.id.clone(), snap)),
            Err(e) => failed.push((p.id.clone(), e.to_string())),
        }
    }
    Ok((ok, failed))
}

// ---------------------------------------------------------------------------
// Queries & filters
// ---------------------------------------------------------------------------

impl ContextGraph {
    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes
            .binary_search_by(|n| n.id.as_str().cmp(id))
            .ok()
            .map(|i| &self.nodes[i])
    }

    pub fn nodes_of_kind(&self, kind: NodeKind) -> impl Iterator<Item = &GraphNode> {
        self.nodes.iter().filter(move |n| n.kind == kind)
    }

    pub fn edges_of_kind(&self, kind: EdgeKind) -> impl Iterator<Item = &GraphEdge> {
        self.edges.iter().filter(move |e| e.kind == kind)
    }

    pub fn has_edge(&self, kind: EdgeKind, source: &str, target: &str) -> bool {
        let id = edge_id(kind, source, target);
        self.edges.binary_search_by(|e| e.id.cmp(&id)).is_ok()
    }

    pub fn stats(&self) -> GraphStats {
        let mut by_kind = BTreeMap::new();
        for n in &self.nodes {
            let key = serde_json::to_value(n.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            *by_kind.entry(key).or_insert(0) += 1;
        }
        GraphStats {
            nodes: self.nodes.len(),
            edges: self.edges.len(),
            by_kind,
        }
    }

    /// Structural problems: duplicate ids, dangling or self-referencing edges,
    /// unsorted output. An empty list means the graph is consistent.
    pub fn validate(&self) -> Vec<String> {
        let mut issues = Vec::new();
        let mut ids = HashSet::new();
        for n in &self.nodes {
            if !ids.insert(n.id.as_str()) {
                issues.push(format!("duplicate node id {}", n.id));
            }
        }
        let mut edge_ids = HashSet::new();
        for e in &self.edges {
            if !edge_ids.insert(e.id.as_str()) {
                issues.push(format!("duplicate edge id {}", e.id));
            }
            if !ids.contains(e.source.as_str()) {
                issues.push(format!("edge {} has dangling source", e.id));
            }
            if !ids.contains(e.target.as_str()) {
                issues.push(format!("edge {} has dangling target", e.id));
            }
            if e.source == e.target {
                issues.push(format!("edge {} is a self loop", e.id));
            }
        }
        if !self.nodes.windows(2).all(|w| w[0].id < w[1].id) {
            issues.push("nodes are not sorted by id".into());
        }
        if !self.edges.windows(2).all(|w| w[0].id < w[1].id) {
            issues.push("edges are not sorted by id".into());
        }
        issues
    }

    /// Subgraph of the given nodes and the edges among them.
    pub fn induced(&self, keep: &HashSet<String>) -> ContextGraph {
        ContextGraph {
            nodes: self.nodes.iter().filter(|n| keep.contains(&n.id)).cloned().collect(),
            edges: self
                .edges
                .iter()
                .filter(|e| keep.contains(&e.source) && keep.contains(&e.target))
                .cloned()
                .collect(),
        }
    }

    pub fn filter_kinds(&self, kinds: &[NodeKind]) -> ContextGraph {
        let keep = self
            .nodes
            .iter()
            .filter(|n| kinds.contains(&n.kind))
            .map(|n| n.id.clone())
            .collect();
        self.induced(&keep)
    }

    pub fn filter_projects(&self, project_ids: &[String]) -> ContextGraph {
        let keep = self
            .nodes
            .iter()
            .filter(|n| n.project_id.as_ref().is_some_and(|p| project_ids.contains(p)))
            .map(|n| n.id.clone())
            .collect();
        self.induced(&keep)
    }

    /// Nodes whose label or any string metadata contains `keyword`
    /// (full-width / case insensitive).
    pub fn search(&self, keyword: &str) -> Vec<&GraphNode> {
        let kw = normalize_text(keyword.trim());
        if kw.is_empty() {
            return Vec::new();
        }
        self.nodes
            .iter()
            .filter(|n| {
                normalize_text(&n.label).contains(&kw)
                    || n.metadata.values().any(|v| match v {
                        Value::String(s) => normalize_text(s).contains(&kw),
                        _ => false,
                    })
            })
            .collect()
    }

    /// Direct neighbours with the connecting edge, sorted by (edge id, node id).
    pub fn neighbors(&self, node_id: &str) -> Vec<Neighbor> {
        let mut out: Vec<Neighbor> = self
            .edges
            .iter()
            .filter_map(|e| {
                let (other, direction) = if e.source == node_id {
                    (&e.target, Direction::Outgoing)
                } else if e.target == node_id {
                    (&e.source, Direction::Incoming)
                } else {
                    return None;
                };
                self.node(other).map(|n| Neighbor {
                    node: n.clone(),
                    edge: e.clone(),
                    direction,
                })
            })
            .collect();
        out.sort_by(|a, b| a.edge.id.cmp(&b.edge.id).then(a.node.id.cmp(&b.node.id)));
        out
    }

    /// Nodes within `depth` hops (edges treated as undirected) and their edges.
    pub fn subgraph_around(&self, node_id: &str, depth: usize) -> ContextGraph {
        if self.node(node_id).is_none() {
            return ContextGraph::default();
        }
        let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in &self.edges {
            adjacency.entry(&e.source).or_default().push(&e.target);
            adjacency.entry(&e.target).or_default().push(&e.source);
        }
        let mut keep: BTreeSet<&str> = BTreeSet::from([node_id]);
        let mut frontier = vec![node_id];
        for _ in 0..depth {
            let mut next = Vec::new();
            for id in frontier {
                for &n in adjacency.get(id).into_iter().flatten() {
                    if keep.insert(n) {
                        next.push(n);
                    }
                }
            }
            frontier = next;
        }
        self.induced(&keep.into_iter().map(str::to_string).collect())
    }

    /// Apply kind / project filters, then the keyword (optionally with neighbours).
    pub fn apply(&self, filter: &GraphFilter) -> ContextGraph {
        let mut g = self.clone();
        if let Some(kinds) = &filter.kinds {
            g = g.filter_kinds(kinds);
        }
        if let Some(pids) = &filter.project_ids {
            g = g.filter_projects(pids);
        }
        if let Some(kw) = filter.keyword.as_deref().filter(|k| !k.trim().is_empty()) {
            let mut keep: HashSet<String> = g.search(kw).into_iter().map(|n| n.id.clone()).collect();
            if filter.include_neighbors {
                let matched: Vec<String> = keep.iter().cloned().collect();
                for id in matched {
                    keep.extend(g.neighbors(&id).into_iter().map(|n| n.node.id));
                }
            }
            g = g.induced(&keep);
        }
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: NodeKind, label: &str) -> GraphNode {
        GraphNode {
            id: id.into(),
            kind,
            label: label.into(),
            project_id: Some("p".into()),
            metadata: BTreeMap::new(),
        }
    }

    fn sample() -> ContextGraph {
        let mut b = Builder::default();
        b.node(node("project:p", NodeKind::Project, "P"));
        b.node(node("term:t", NodeKind::Term, "ト書き"));
        b.node(node("decision:d", NodeKind::Decision, "SQLite 採用"));
        b.edge(EdgeKind::BelongsTo, "term:t", "project:p", EdgeOrigin::Structural);
        b.edge(EdgeKind::BelongsTo, "decision:d", "project:p", EdgeOrigin::Structural);
        b.edge(EdgeKind::References, "decision:d", "term:t", EdgeOrigin::Inferred);
        b.finish()
    }

    #[test]
    fn builder_rejects_dangling_and_self_edges_and_dedupes() {
        let mut b = Builder::default();
        b.node(node("a", NodeKind::Term, "a"));
        b.node(node("a", NodeKind::Term, "dup"));
        assert!(!b.edge(EdgeKind::References, "a", "missing", EdgeOrigin::Inferred));
        assert!(!b.edge(EdgeKind::References, "a", "a", EdgeOrigin::Inferred));
        let g = b.finish();
        assert_eq!(g.nodes.len(), 1);
        assert_eq!(g.nodes[0].label, "a");
        assert!(g.edges.is_empty());
    }

    #[test]
    fn filters_and_neighbors() {
        let g = sample();
        assert!(g.validate().is_empty());
        let terms = g.filter_kinds(&[NodeKind::Term, NodeKind::Project]);
        assert_eq!(terms.nodes.len(), 2);
        assert_eq!(terms.edges.len(), 1);
        let n = g.neighbors("term:t");
        assert_eq!(n.len(), 2);
        assert!(n.iter().any(|x| x.direction == Direction::Incoming && x.node.id == "decision:d"));
        assert_eq!(g.search("sqlite").len(), 1);
        assert_eq!(g.subgraph_around("decision:d", 1).nodes.len(), 3);
        assert_eq!(g.subgraph_around("missing", 2), ContextGraph::default());
        let focused = g.apply(&GraphFilter {
            keyword: Some("ト書き".into()),
            include_neighbors: true,
            ..Default::default()
        });
        assert_eq!(focused.nodes.len(), 3);
    }

    #[test]
    fn ids_are_stable() {
        assert_eq!(scenario_node_id("p1", "s"), "scenario:p1:s");
        assert_eq!(
            edge_id(EdgeKind::ParentOf, "scenario:p1:a", "scenario:p1:b"),
            "parent_of:scenario:p1:a->scenario:p1:b"
        );
    }
}
