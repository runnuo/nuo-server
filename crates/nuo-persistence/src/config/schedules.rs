//! Owner-authored schedules live exclusively in the server domain.
//! Parsing and validation are shared by config check and runtime loading.
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

mod routing;
mod watch;
pub use routing::{AppRoute, AppRouting, valid_provider_endpoint};
pub use watch::{Watch, WatchSource};

const MAX_INTERVAL_SECS: u32 = 31_536_000;

/// Live subset of server.toml. Reload never re-applies unrelated domain files,
/// and a parse error must not terminate a running daemon.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScheduleSettings {
    pub schedules: Vec<Schedule>,
    pub spawn: Option<Vec<String>>,
    pub delegated_tools: Vec<nuo_protocol::spawn::DelegatedToolGrant>,
    pub workflows: Vec<String>,
}

impl ScheduleSettings {
    pub fn read(path: &Path) -> Result<Self, String> {
        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.to_string()),
        };
        Self::parse_source(&source)
    }

    /// Validate exactly the text an owner operation is about to replace or publish.
    pub fn parse_source(source: &str) -> Result<Self, String> {
        let doc: super::DomainServerFile =
            toml::from_str(source).map_err(|e| format!("invalid server.toml: {}", e.message()))?;
        let grants = doc.collaboration.unwrap_or_default();
        Ok(Self {
            schedules: doc.schedules,
            spawn: grants.spawn,
            workflows: grants.workflows,
            delegated_tools: grants.delegated_tools,
        })
    }
}

/// Tracking requires structured model output. It is opt-in, even on event plans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Notify {
    Off,
    #[default]
    High,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Tracking {
    pub notify: Notify,
}

/// Owner-defined bounds for pursuing the schedule's prompt. Delegate IDs
/// restrict the planner's choices and confer no spawn permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Goal {
    pub domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegates: Vec<String>,
    pub min_interval_secs: u32,
    pub max_interval_secs: u32,
}

/// One research assignment. A role may cover several distinct domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scout {
    pub domain: String,
    #[serde(alias = "agent")]
    pub role: String,
}

/// Bounds on the host's choice of interval between patrol cycles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Planning {
    pub min_interval_secs: u32,
    pub max_interval_secs: u32,
    /// Opt in without changing the serialized policy of existing patrols.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub learning: bool,
}

/// Repeated team surveys share the schedule's lifetime attempt budget.
/// Monetary thresholds use billionths of one US dollar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patrol {
    pub runs_per_cycle: u32,
    pub recheck_after_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_budget_nano_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_budget_nano_usd: Option<u64>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub planning: Option<Planning>,
}

/// Owner-defined candidates and automatic approvals. An explicit empty table
/// permits manual review of mergers and retirements without allowing additions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Governance {
    #[serde(
        default,
        deserialize_with = "parse_tables",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub candidates: Vec<Scout>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_add: Vec<String>,
}

/// Planned patrols can explore after existing work. Publishing verified
/// findings and selecting a source are independent owner decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Exploration {
    pub idle_cycles: u32,
    pub publish_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_from: Option<String>,
}

impl Default for Exploration {
    fn default() -> Self {
        Self {
            idle_cycles: 2,
            publish_verified: false,
            share_from: None,
        }
    }
}

/// Owner limits for pursuing a research question across patrol cycles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Agenda {
    pub auto_start: bool,
    pub max_probes: u32,
    pub lifetime_cycles: u32,
}

impl Default for Agenda {
    fn default() -> Self {
        Self {
            auto_start: false,
            max_probes: 2,
            lifetime_cycles: 6,
        }
    }
}

/// Owner-defined priorities and a shared lifetime cap on agenda probes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strategy {
    pub max_probes: u32,
    #[serde(deserialize_with = "parse_tables")]
    pub milestones: Vec<Milestone>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub evolution: Option<Evolution>,
}

/// Lifetime limit on changes to a patrol's research milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Evolution {
    pub max_changes: u32,
}

impl Default for Evolution {
    fn default() -> Self {
        Self { max_changes: 8 }
    }
}

/// A research objective assigned to a survey domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Milestone {
    pub id: String,
    pub domain: String,
    pub objective: String,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

fn default_weight() -> u32 {
    1
}

/// The schedule's role reviews and summarizes each survey. A team runs
/// once unless the owner opts in to a recurring patrol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Team {
    #[serde(deserialize_with = "parse_tables")]
    pub scouts: Vec<Scout>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub patrol: Option<Patrol>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub governance: Option<Governance>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub exploration: Option<Exploration>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub agenda: Option<Agenda>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub strategy: Option<Strategy>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub watch: Option<Watch>,
}

// Derived struct deserializers also accept positional arrays. Require named
// fields so adding a field cannot change the meaning of an existing plan.
struct Table<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Table<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
        use std::marker::PhantomData;

        struct NamedFields<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for NamedFields<T> {
            type Value = Table<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a table with named fields")
            }

            fn visit_map<A: MapAccess<'de>>(self, fields: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(fields)).map(Table)
            }
        }
        d.deserialize_map(NamedFields(PhantomData))
    }
}

fn parse_table<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Table::deserialize(d).map(|Table(value)| Some(value))
}

fn parse_tables<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    let tables = Vec::<Table<T>>::deserialize(d)?;
    Ok(tables.into_iter().map(|Table(value)| value).collect())
}

fn valid_scheduled_role(id: &str) -> bool {
    nuo_protocol::is_valid_agent_definition_id(id) && !matches!(id, "debug" | "title")
}

fn validate_interval(every_secs: u32) -> Result<(), &'static str> {
    if !(60..=MAX_INTERVAL_SECS).contains(&every_secs) {
        return Err("every_secs must be between 60 and 31536000");
    }
    Ok(())
}

impl Team {
    fn validate(&self, schedule: &Schedule) -> Result<(), &'static str> {
        if schedule.event_driven() || schedule.cooldown_secs.is_some() || schedule.goal.is_some() {
            return Err("team cannot be combined with event triggers, cooldown_secs or goal");
        }
        if schedule.tracking.is_none() {
            return Err("team requires tracking");
        }
        if self
            .exploration
            .as_ref()
            .and_then(|e| e.share_from.as_ref())
            == Some(&schedule.id)
        {
            return Err("team.exploration.share_from must name a different schedule");
        }
        self.validate_clock(schedule.every_secs)?;
        self.validate_roster(
            &schedule.role,
            schedule.max_runs.ok_or("team requires max_runs")?,
        )
    }

    /// Recurrence requires explicit patrol settings and a valid base clock.
    pub fn validate_clock(&self, every_secs: Option<u32>) -> Result<(), &'static str> {
        match (self.patrol, every_secs) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err("a recurring team requires team.patrol"),
            (Some(_), None) => Err("team.patrol requires every_secs"),
            (Some(patrol), Some(every)) => {
                validate_interval(every)?;
                if !(1..=MAX_INTERVAL_SECS).contains(&patrol.recheck_after_secs) {
                    return Err("team.patrol.recheck_after_secs must be between 1 and 31536000");
                }
                if let Some(planning) = patrol.planning
                    && (!(60..=every).contains(&planning.min_interval_secs)
                        || !(every..=MAX_INTERVAL_SECS).contains(&planning.max_interval_secs))
                {
                    return Err(
                        "team.patrol.planning requires 60 <= min_interval_secs <= every_secs <= max_interval_secs <= 31536000",
                    );
                }
                Ok(())
            }
        }
    }

    /// The same membership and budget invariants apply when recovering
    /// claims while the owner configuration is unavailable. `max_runs` is
    /// always the lifetime limit, including for a patrol.
    pub fn validate_roster(&self, reviewer: &str, max_runs: u32) -> Result<(), &'static str> {
        if !valid_scheduled_role(reviewer) {
            return Err("team reviewer must be a read-only role");
        }
        if !(2..=8).contains(&self.scouts.len()) {
            return Err("team.scouts must contain 2–8 assignments");
        }
        let min_runs = self.scouts.len() as u32 + 1;
        if let Some(patrol) = self.patrol {
            if !(min_runs..=32).contains(&patrol.runs_per_cycle) {
                return Err(
                    "team.patrol.runs_per_cycle must cover every scout and the reviewer, up to 32",
                );
            }
            if max_runs < patrol.runs_per_cycle {
                return Err("max_runs must cover at least one full patrol cycle");
            }
            if patrol.cycle_budget_nano_usd == Some(0) || patrol.total_budget_nano_usd == Some(0) {
                return Err("team.patrol budget thresholds must be positive");
            }
            if let (Some(cycle), Some(total)) =
                (patrol.cycle_budget_nano_usd, patrol.total_budget_nano_usd)
                && cycle > total
            {
                return Err("cycle_budget_nano_usd must not exceed total_budget_nano_usd");
            }
        } else if !(min_runs..=32).contains(&max_runs) {
            return Err("team requires max_runs from the number of scouts plus one through 32");
        }
        let mut domains = HashSet::new();
        for scout in &self.scouts {
            if !Schedule::valid_topic(&scout.domain) || !domains.insert(scout.domain.as_str()) {
                return Err("team scouts must have distinct valid domain labels");
            }
            if scout.role == reviewer || !valid_scheduled_role(&scout.role) {
                return Err("team scouts require read-only roles distinct from the reviewer");
            }
        }
        if let Some(governance) = &self.governance {
            if self.patrol.and_then(|p| p.planning).is_none() {
                return Err("team.governance requires team.patrol.planning");
            }
            governance.validate(&self.scouts)?;
        }
        if let Some(exploration) = &self.exploration {
            if self.patrol.and_then(|p| p.planning).is_none() {
                return Err("team.exploration requires team.patrol.planning");
            }
            if !(1..=8).contains(&exploration.idle_cycles) {
                return Err("team.exploration.idle_cycles must be between 1 and 8");
            }
            if exploration
                .share_from
                .as_ref()
                .is_some_and(|id| !Schedule::valid_topic(id))
            {
                return Err("team.exploration.share_from must be a valid schedule ID");
            }
        }
        if let Some(agenda) = self.agenda {
            if self.exploration.is_none() {
                return Err("team.agenda requires team.exploration");
            }
            if self
                .patrol
                .is_none_or(|p| p.runs_per_cycle < self.scouts.len() as u32 + 3)
            {
                return Err(
                    "team.agenda requires runs_per_cycle to cover every scout, a probe, review and report",
                );
            }
            if !(1..=4).contains(&agenda.max_probes) {
                return Err("team.agenda.max_probes must be between 1 and 4");
            }
            if !(1..=8).contains(&agenda.lifetime_cycles) {
                return Err("team.agenda.lifetime_cycles must be between 1 and 8");
            }
            if agenda.max_probes > agenda.lifetime_cycles {
                return Err("team.agenda.max_probes must not exceed lifetime_cycles");
            }
        }
        if let Some(strategy) = &self.strategy {
            if self.agenda.is_none() {
                return Err("team.strategy requires team.agenda");
            }
            strategy.validate(&domains, max_runs)?;
        }
        if let Some(watch) = &self.watch {
            if self.patrol.is_none() {
                return Err("team.watch requires team.patrol");
            }
            if self.governance.is_some() {
                return Err("team.watch requires a fixed roster without team.governance");
            }
            if self
                .exploration
                .as_ref()
                .is_some_and(|policy| policy.share_from.is_some())
            {
                return Err("team.watch cannot be combined with team.exploration.share_from");
            }
            watch.validate(domains)?;
        }
        Ok(())
    }
}

impl Strategy {
    fn validate(&self, domains: &HashSet<&str>, max_runs: u32) -> Result<(), &'static str> {
        if !(1..=64).contains(&self.max_probes) || self.max_probes > max_runs {
            return Err(
                "team.strategy.max_probes must be between 1 and 64 and not exceed max_runs",
            );
        }
        if !(1..=8).contains(&self.milestones.len()) {
            return Err("team.strategy requires 1–8 milestones");
        }
        if let Some(evolution) = self.evolution
            && !(1..=16).contains(&evolution.max_changes)
        {
            return Err("team.strategy.evolution.max_changes must be between 1 and 16");
        }
        let mut ids = HashSet::new();
        for milestone in &self.milestones {
            milestone.validate()?;
            if !ids.insert(&milestone.id) {
                return Err("team.strategy milestones must have distinct IDs");
            }
            if !domains.contains(milestone.domain.as_str()) {
                return Err("team.strategy milestone must name an initial scout domain");
            }
        }
        Ok(())
    }
}

impl Milestone {
    /// Validate the fields shared by initial milestones and proposed changes.
    /// The caller checks ID uniqueness and domain membership in its roster.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !Schedule::valid_topic(&self.id) || !Schedule::valid_topic(&self.domain) {
            return Err("team.strategy milestone ID and domain must be valid topic labels");
        }
        if !(1..=8).contains(&self.weight) {
            return Err("team.strategy milestone weight must be between 1 and 8");
        }
        let objective = &self.objective;
        if objective.is_empty() || objective.len() > 384 || objective.trim() != objective {
            return Err("team.strategy milestone objective must be trimmed and 1–384 bytes");
        }
        if objective.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        }) {
            return Err("unsafe control character in team.strategy milestone objective");
        }
        Ok(())
    }
}

impl Governance {
    fn validate(&self, initial: &[Scout]) -> Result<(), &'static str> {
        if self.candidates.len() > 8 {
            return Err("team.governance permits at most 8 candidates");
        }
        let mut candidates = HashSet::new();
        for candidate in &self.candidates {
            if !Schedule::valid_topic(&candidate.domain)
                || initial.iter().any(|s| s.domain == candidate.domain)
                || !candidates.insert(&candidate.domain)
            {
                return Err(
                    "team.governance candidates must have distinct valid new domain labels",
                );
            }
            if !initial.iter().any(|s| s.role == candidate.role) {
                return Err("team.governance candidates must reuse an initial scout role");
            }
        }
        if self.auto_add.iter().any(|d| !candidates.remove(d)) {
            return Err("team.governance.auto_add must list distinct candidate domains");
        }
        Ok(())
    }
}

impl Goal {
    fn validate(&self, schedule: &Schedule) -> Result<(), &'static str> {
        let every = schedule
            .every_secs
            .ok_or("goal requires a recurring schedule with every_secs")?;
        if schedule.tracking.is_none() || schedule.max_runs.is_none() {
            return Err("goal requires tracking and an explicit positive max_runs");
        }
        if !(1..=every).contains(&self.min_interval_secs)
            || !(every..=MAX_INTERVAL_SECS).contains(&self.max_interval_secs)
        {
            return Err(
                "goal requires 1 <= min_interval_secs <= every_secs <= max_interval_secs <= 31536000",
            );
        }
        let mut domains = HashSet::new();
        if !(1..=16).contains(&self.domains.len())
            || self
                .domains
                .iter()
                .any(|id| !Schedule::valid_topic(id) || !domains.insert(id))
        {
            return Err("goal.domains must contain 1–16 distinct valid topic labels");
        }
        let mut delegates = HashSet::new();
        if self.delegates.len() > 8
            || self.delegates.iter().any(|id| {
                id == &schedule.role || !valid_scheduled_role(id) || !delegates.insert(id)
            })
        {
            return Err(
                "goal.delegates permits up to 8 distinct read-only roles other than the scheduled role",
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppPlan {
    /// Only the owner can grant a workflow access to specific model routes.
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub routing: Option<AppRouting>,
    /// Opt in to durable, owner-only answers to application prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_wait_secs: Option<u32>,
    /// Shared deadline across all decisions and waves within one claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_timeout_secs: Option<u32>,
    /// Minimum delay after the first failed cycle, doubled up to one hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_backoff_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_actions: Vec<String>,
    pub id: String,
    pub sha256: String,
    pub state_version: u32,
    pub max_tasks: u32,
    #[serde(default)]
    pub delegates: Vec<String>,
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub settings: serde_json::Value,
    pub max_cost_nano_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_budget_nano_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_budget_nano_usd: Option<u64>,
}

impl AppPlan {
    fn validate(&self, plan: &Schedule) -> Result<(), &'static str> {
        if self
            .human_wait_secs
            .is_some_and(|s| !(1..=nuo_protocol::workflow::MAX_WAIT_SECS).contains(&s))
        {
            return Err("human_wait_secs must be between 1 and 86400");
        }
        if self
            .cycle_timeout_secs
            .is_some_and(|s| !(1..=86400).contains(&s))
        {
            return Err("cycle_timeout_secs must be between 1 and 86400");
        }
        if self
            .failure_backoff_secs
            .is_some_and(|s| !(1..=3600).contains(&s))
        {
            return Err("failure_backoff_secs must be between 1 and 3600");
        }
        if self.remote_actions.len() > 16
            || self.remote_actions.iter().enumerate().any(|(i, a)| {
                a.len() > 48
                    || !nuo_protocol::is_valid_agent_definition_id(a)
                    || self.remote_actions[..i].contains(a)
            })
        {
            return Err("remote_actions must contain distinct action identifiers");
        }
        if plan.team.is_some() || plan.goal.is_some() || plan.max_runs.is_none() {
            return Err("app requires max_runs and cannot use goal or team");
        }
        if !Schedule::valid_topic(&self.id)
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || self.state_version == 0
            || !(1..=16).contains(&self.max_tasks)
            || self.max_cost_nano_usd == Some(0)
            || self.cycle_budget_nano_usd == Some(0)
            || self.task_budget_nano_usd == Some(0)
            || self.settings.to_string().len() > 16384
        {
            return Err("invalid app identity, task limit, cost limit or settings");
        }
        let mut seen = HashSet::from([&plan.role]);
        if self.delegates.len() > 7
            || self
                .delegates
                .iter()
                .any(|r| !valid_scheduled_role(r) || !seen.insert(r))
        {
            return Err("app delegates must be distinct read-only roles");
        }
        if let Some(routing) = &self.routing {
            if self.max_cost_nano_usd.is_none() {
                return Err("app.routing requires a positive max_cost_nano_usd");
            }
            routing.validate(&seen)?;
        }
        let mut urls = HashSet::new();
        if self.pages.len() > 8
            || self
                .pages
                .iter()
                .any(|u| watch::public_url(u).is_none_or(|url| !urls.insert(url)))
        {
            return Err("app pages must be distinct public HTTPS URLs");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub app: Option<AppPlan>,
    pub id: String,
    pub session: String,
    #[serde(alias = "agent")]
    pub role: String,
    pub prompt: String,
    /// Local owner signal or a tracked plan in this session. Both are
    /// alternatives to a wall-clock trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<Tracking>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub goal: Option<Goal>,
    #[serde(
        default,
        deserialize_with = "parse_table",
        skip_serializing_if = "Option::is_none"
    )]
    pub team: Option<Team>,
    /// Absolute first occurrence. Without it a recurring plan starts immediately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<jiff::Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    #[serde(default = "timeout")]
    pub timeout_secs: u32,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn timeout() -> u32 {
    300
}
fn enabled() -> bool {
    true
}

impl Schedule {
    pub fn valid_topic(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 48
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }

    pub fn event_driven(&self) -> bool {
        self.on_event.is_some() || self.on_change.is_some()
    }

    /// A follower runs under its own grants. Even change keys may contain
    /// private data, so this workflow cannot publish to another schedule.
    pub fn has_private_routing(&self) -> bool {
        self.app
            .as_ref()
            .and_then(|app| app.routing.as_ref())
            .is_some_and(|routing| routing.private)
    }

    fn exploration(&self) -> Option<&Exploration> {
        self.team.as_ref()?.exploration.as_ref()
    }

    // Teams cannot use event triggers, so these two edges are mutually exclusive.
    fn predecessor(&self) -> Option<&String> {
        self.on_change
            .as_ref()
            .or_else(|| self.exploration()?.share_from.as_ref())
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if !Self::valid_topic(&self.id) {
            return Err("id must contain 1–48 ASCII letters, digits, '-' or '_'");
        }
        if self.session.is_empty()
            || self.session.len() > 256
            || self
                .session
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '/')
        {
            return Err("session must be a full hosted session ID");
        }
        if !valid_scheduled_role(&self.role) {
            return Err("role must name a read-only spawn template");
        }
        if self.prompt.trim().is_empty() || self.prompt.len() > 32768 {
            return Err("prompt must be nonempty and at most 32768 bytes");
        }
        if self.at.is_some_and(|t| t.subsec_nanosecond() != 0) {
            return Err("at must specify whole seconds");
        }
        if !(1..=3600).contains(&self.timeout_secs) {
            return Err("timeout_secs must be between 1 and 3600");
        }
        if let Some(app) = &self.app {
            app.validate(self)?;
        }
        if let Some(team) = &self.team {
            return team.validate(self);
        }
        match (self.on_event.as_deref(), self.on_change.as_deref()) {
            (None, None) => {
                if self.at.is_none() && self.every_secs.is_none() {
                    return Err("set a clock, on_event or on_change");
                }
                if self.cooldown_secs.is_some() {
                    return Err("cooldown_secs applies only to event triggers");
                }
            }
            (Some(topic), None) | (None, Some(topic)) => {
                if self.at.is_some() || self.every_secs.is_some() || !Self::valid_topic(topic) {
                    return Err("use one valid event topic or source schedule ID without a clock");
                }
                if self
                    .cooldown_secs
                    .is_some_and(|n| !(1..=86_400).contains(&n))
                {
                    return Err("cooldown_secs must be between 1 and 86400");
                }
            }
            _ => return Err("choose only one event trigger"),
        }
        if let Some(every) = self.every_secs {
            validate_interval(every)?;
        }
        if self.max_runs == Some(0)
            || (!self.event_driven()
                && self.every_secs.is_none()
                && self.max_runs.is_some_and(|n| n != 1))
        {
            return Err("max_runs must be positive and one-shot schedules permit one run");
        }
        if let Some(goal) = &self.goal {
            goal.validate(self)?;
        }
        Ok(())
    }
}

pub(super) fn parse<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Schedule>, D::Error> {
    let schedules = Vec::<Schedule>::deserialize(d)?;
    if schedules.len() > 64 {
        return Err(D::Error::custom("at most 64 schedules are allowed"));
    }
    let mut ids = HashMap::new();
    for (index, spec) in schedules.iter().enumerate() {
        spec.validate()
            .map_err(|e| D::Error::custom(format!("schedules[{index}]: {e}")))?;
        if ids.insert(&spec.id, spec).is_some() {
            return Err(D::Error::custom(format!(
                "duplicate schedule id '{}'",
                spec.id
            )));
        }
    }
    // A single predecessor per plan keeps validation and replay deterministic.
    // Resolve by ID after loading the whole list to allow forward references.
    for plan in &schedules {
        let mut seen = HashSet::new();
        let mut current = plan;
        while let Some(upstream) = current.predecessor() {
            if !seen.insert(&current.id) {
                let edge = if current.on_change.is_some() {
                    "on_change"
                } else {
                    "share_from"
                };
                return Err(D::Error::custom(format!(
                    "cycle in {edge} for '{}'",
                    plan.id
                )));
            }
            let source = ids
                .get(upstream)
                .ok_or_else(|| D::Error::custom(format!("unknown source schedule '{upstream}'")))?;
            if source.has_private_routing() {
                return Err(D::Error::custom(format!(
                    "private workflow '{upstream}' cannot be an on_change or share_from source"
                )));
            }
            if current.on_change.is_some() {
                if source.session != plan.session || source.tracking.is_none() {
                    return Err(D::Error::custom(format!(
                        "source '{upstream}' must track findings in the same session"
                    )));
                }
            } else if source.session != plan.session
                || !source.exploration().is_some_and(|e| e.publish_verified)
            {
                return Err(D::Error::custom(format!(
                    "share_from source '{upstream}' must publish verified findings in the same session"
                )));
            }
            current = source;
        }
    }
    Ok(schedules)
}
