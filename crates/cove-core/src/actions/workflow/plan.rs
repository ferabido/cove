//! Planning: a workflow and an event become the jobs of a run.
//!
//! Each job of the file becomes one planned job, a job with a `strategy.matrix` one per combination. The
//! planned job carries the workflow the runner receives: the file with exactly that job, its name written
//! out and its matrix cut down to the one combination (the runner reads the values from there).
//!
//! Ported in behaviour from Gitea's `jobparser` (MIT, `github.com/nektos/act` fork): one single-job
//! workflow per job and matrix combination; the job name `name (v1, v2)` for a matrix; `needs` kept as
//! written. The order of the combinations is the order of the keys in the file, the last key varying
//! fastest. See THIRD-PARTY-NOTICES.md.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::expr::{self, Env, ExprError};
use super::node::{Node, WorkflowError};
use super::trigger::{EventTrigger, PullRequestEvent, PushEvent, parse_on};

/// The most jobs one workflow plans (a matrix counts its combinations).
pub const JOBS_MAX: usize = 256;
/// The longest job name kept.
const NAME_MAX_CHARS: usize = 255;

/// A workflow file, read.
#[derive(Clone, Debug)]
pub struct Workflow {
    root: Node,
    /// The path of the file.
    pub file: String,
    /// The name (`name:`, else the file name).
    pub name: String,
    /// The events that start it.
    pub triggers: Vec<EventTrigger>,
    jobs: Vec<(String, Node)>,
}

/// What planning knows of the event.
#[derive(Clone, Debug, Default)]
pub struct PlanContext {
    /// The `github` context (also served as `gitea`).
    pub github: Value,
    /// The `vars` context.
    pub vars: BTreeMap<String, String>,
    /// The `inputs` context (`workflow_dispatch`).
    pub inputs: Value,
}

impl PlanContext {
    fn env(&self) -> Env {
        let vars: Map<String, Value> = self
            .vars
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        Env::new()
            .with("github", self.github.clone())
            .with("gitea", self.github.clone())
            .with("vars", Value::Object(vars))
            .with(
                "inputs",
                if self.inputs.is_null() {
                    Value::Object(Map::new())
                } else {
                    self.inputs.clone()
                },
            )
    }
}

/// The concurrency group of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Concurrency {
    /// The group.
    pub group: String,
    /// A new run of the group cancels the ones before it.
    pub cancel_in_progress: bool,
}

/// One job a runner will get.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedJob {
    /// The key in the file.
    pub key: String,
    /// The display name.
    pub name: String,
    /// The keys of the jobs it needs.
    pub needs: Vec<String>,
    /// The labels a runner needs.
    pub runs_on: Vec<String>,
    /// The workflow with this one job (JSON text).
    pub payload: String,
    /// It has an `if:` the runner evaluates.
    pub has_condition: bool,
    /// Its `if:` is false for this event: it is created skipped.
    pub skipped: bool,
    /// `timeout-minutes`; 0: none given.
    pub timeout_minutes: u32,
}

/// The plan of one workflow for one event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// `run-name`, when it has a value on the server.
    pub run_name: Option<String>,
    /// The concurrency group.
    pub concurrency: Option<Concurrency>,
    /// The jobs, in file order (a matrix: in combination order).
    pub jobs: Vec<PlannedJob>,
}

impl Workflow {
    /// Reads a workflow file.
    ///
    /// Errors: invalid YAML, no `on`, no `jobs`, a job that is no mapping, a `needs` of a job that does not
    /// exist or that makes a cycle, a job without `runs-on`.
    pub fn parse(file: &str, content: &str) -> Result<Workflow, WorkflowError> {
        let root = Node::parse(content)?;
        if !matches!(root, Node::Map(_)) {
            return Err(WorkflowError::new("a workflow is a YAML mapping"));
        }
        let triggers = parse_on(root.get("on"))?;
        let Some(Node::Map(job_entries)) = root.get("jobs") else {
            return Err(WorkflowError::new("the workflow has no `jobs`"));
        };
        if job_entries.is_empty() {
            return Err(WorkflowError::new("the workflow has no jobs"));
        }
        let mut jobs = Vec::new();
        for (key, node) in job_entries {
            if !matches!(node, Node::Map(_)) {
                return Err(WorkflowError::new(format!("job `{key}` is not a mapping")));
            }
            if node.get("uses").is_some() {
                // A reusable workflow: not planned on the server (see the module documentation).
                continue;
            }
            if node.get("runs-on").is_none() {
                return Err(WorkflowError::new(format!("job `{key}` has no `runs-on`")));
            }
            jobs.push((key.clone(), node.clone()));
        }
        if jobs.is_empty() {
            return Err(WorkflowError::new("the workflow has no job a runner can take"));
        }
        let keys: Vec<&str> = jobs.iter().map(|(k, _)| k.as_str()).collect();
        let needs_of = |node: &Node| node.get("needs").map(Node::string_list).unwrap_or_default();
        for (key, node) in &jobs {
            for need in needs_of(node) {
                if !keys.contains(&need.as_str()) {
                    return Err(WorkflowError::new(format!(
                        "job `{key}` needs `{need}`, which does not exist"
                    )));
                }
            }
        }
        // A cycle: a job that is reached again while walking its needs.
        for (key, _) in &jobs {
            let mut stack = vec![key.clone()];
            let mut seen: Vec<String> = Vec::new();
            while let Some(current) = stack.pop() {
                let Some((_, node)) = jobs.iter().find(|(k, _)| *k == current) else {
                    continue;
                };
                for need in needs_of(node) {
                    if need == *key {
                        return Err(WorkflowError::new(format!(
                            "job `{key}` needs itself through its needs"
                        )));
                    }
                    if !seen.contains(&need) {
                        seen.push(need.clone());
                        stack.push(need);
                    }
                }
            }
        }
        let name = root
            .get("name")
            .and_then(Node::scalar)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| file.rsplit('/').next().unwrap_or(file).to_owned());
        Ok(Workflow {
            root,
            file: file.to_owned(),
            name,
            triggers,
            jobs,
        })
    }

    /// Whether a push starts the workflow.
    pub fn is_triggered_by_push(&self, event: PushEvent<'_>) -> bool {
        self.triggers.iter().any(|t| t.matches_push(event))
    }

    /// Whether a pull request activity starts the workflow.
    pub fn is_triggered_by_pull_request(&self, event: PullRequestEvent<'_>) -> bool {
        self.triggers.iter().any(|t| t.matches_pull_request(event))
    }

    /// Whether an activity of `name` (`issues`, `release`, ...) starts the workflow.
    pub fn is_triggered_by_activity(&self, name: &str, action: &str) -> bool {
        self.triggers.iter().any(|t| t.matches_activity(name, action))
    }

    /// The `workflow_dispatch` trigger, when there is one.
    pub fn dispatch_trigger(&self) -> Option<&EventTrigger> {
        self.triggers.iter().find(|t| t.name == "workflow_dispatch")
    }

    /// The cron entries of the `schedule` triggers.
    pub fn cron_entries(&self) -> Vec<String> {
        self.triggers
            .iter()
            .flat_map(EventTrigger::cron_entries)
            .collect()
    }

    /// The jobs of the run this event makes.
    ///
    /// Errors: more than [`JOBS_MAX`] jobs, a malformed matrix.
    pub fn plan(&self, context: &PlanContext) -> Result<Plan, WorkflowError> {
        let env = context.env();
        let mut jobs = Vec::new();
        for (key, node) in &self.jobs {
            for planned in self.plan_job(key, node, &env)? {
                jobs.push(planned);
                if jobs.len() > JOBS_MAX {
                    return Err(WorkflowError::new(format!(
                        "the workflow plans more than {JOBS_MAX} jobs"
                    )));
                }
            }
        }
        let run_name = self
            .root
            .get("run-name")
            .and_then(Node::as_str)
            .and_then(|text| expr::interpolate(text, &env).ok())
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty());
        Ok(Plan {
            run_name,
            concurrency: self.concurrency(&env),
            jobs,
        })
    }

    fn concurrency(&self, env: &Env) -> Option<Concurrency> {
        let node = self.root.get("concurrency")?;
        let (group, cancel) = match node {
            Node::Str(group) => (group.clone(), None),
            Node::Map(_) => (node.get("group")?.scalar()?, node.get("cancel-in-progress")),
            _ => return None,
        };
        let group = expr::interpolate(&group, env).ok()?;
        if group.trim().is_empty() {
            return None;
        }
        let cancel_in_progress = match cancel {
            Some(Node::Bool(b)) => *b,
            Some(Node::Str(text)) => expr::condition(text, env).unwrap_or(false),
            _ => false,
        };
        Some(Concurrency {
            group: group.trim().to_owned(),
            cancel_in_progress,
        })
    }

    fn plan_job(&self, key: &str, node: &Node, env: &Env) -> Result<Vec<PlannedJob>, WorkflowError> {
        let strategy = node.get("strategy");
        let combos = match expand_matrix(strategy, env) {
            Ok(combos) => combos,
            Err(MatrixError::Dynamic) => vec![None],
            Err(MatrixError::Invalid(text)) => {
                return Err(WorkflowError::new(format!("job `{key}`: {text}")));
            }
        };
        let total = combos.len();
        let needs = node.get("needs").map(Node::string_list).unwrap_or_default();
        let timeout_minutes = match node.get("timeout-minutes") {
            Some(Node::Int(i)) => u32::try_from(*i).unwrap_or(0),
            _ => 0,
        };
        let has_condition = node.get("if").is_some_and(|c| match c {
            Node::Str(s) => !s.trim().is_empty(),
            Node::Null => false,
            _ => true,
        });
        let mut planned = Vec::with_capacity(total);
        for (index, combo) in combos.into_iter().enumerate() {
            let matrix = combo
                .as_ref()
                .map(|pairs| Value::Object(pairs.iter().cloned().collect()))
                .unwrap_or_else(|| Value::Object(Map::new()));
            let strategy_value = serde_json::json!({
                "fail-fast": strategy.and_then(|s| s.get("fail-fast")).map_or(Value::Bool(true), Node::to_json),
                "max-parallel": strategy.and_then(|s| s.get("max-parallel")).map_or(Value::Null, Node::to_json),
                "job-index": index,
                "job-total": total,
            });
            let job_env = env
                .extended("matrix", matrix)
                .extended("strategy", strategy_value);
            let name = job_name(key, node, combo.as_deref(), &job_env);
            let runs_on = runs_on(node.get("runs-on"), &job_env);
            let skipped = match node.get("if") {
                Some(Node::Bool(false)) => true,
                Some(Node::Str(text)) => matches!(expr::condition(text, &job_env), Ok(false)),
                _ => false,
            };
            let payload = self.payload(key, node, &name, combo.as_deref());
            planned.push(PlannedJob {
                key: key.to_owned(),
                name,
                needs: needs.clone(),
                runs_on,
                payload,
                has_condition,
                skipped,
                timeout_minutes,
            });
        }
        Ok(planned)
    }

    /// The workflow of one job and combination, as JSON text.
    fn payload(&self, key: &str, node: &Node, name: &str, combo: Option<&[(String, Value)]>) -> String {
        let Node::Map(root) = &self.root else {
            return String::new();
        };
        let mut job = node.as_map().map(<[_]>::to_vec).unwrap_or_default();
        set_entry(&mut job, "name", Node::Str(name.to_owned()));
        if let (Some(combo), Some(strategy)) = (combo, node.get("strategy"))
            && let Node::Map(entries) = strategy
        {
            // The matrix of the one combination: every value a list of one, so the runner reads it back.
            let mut cut: Vec<(String, Node)> =
                entries.iter().filter(|(k, _)| k != "matrix").cloned().collect();
            let matrix = combo
                .iter()
                .map(|(k, v)| (k.clone(), Node::Seq(vec![Node::from_json(v)])))
                .collect();
            cut.push(("matrix".to_owned(), Node::Map(matrix)));
            set_entry(&mut job, "strategy", Node::Map(cut));
        }
        let mut out: Vec<(String, Node)> = root.iter().filter(|(k, _)| k != "jobs").cloned().collect();
        out.push((
            "jobs".to_owned(),
            Node::Map(vec![(key.to_owned(), Node::Map(job))]),
        ));
        Node::Map(out).to_json_text()
    }
}

fn set_entry(entries: &mut Vec<(String, Node)>, key: &str, value: Node) {
    match entries.iter_mut().find(|(k, _)| k == key) {
        Some((_, slot)) => *slot = value,
        None => entries.push((key.to_owned(), value)),
    }
}

fn truncate(name: String) -> String {
    if name.chars().count() > NAME_MAX_CHARS {
        name.chars().take(NAME_MAX_CHARS).collect()
    } else {
        name
    }
}

fn job_name(key: &str, node: &Node, combo: Option<&[(String, Value)]>, env: &Env) -> String {
    let given = node
        .get("name")
        .and_then(Node::scalar)
        .filter(|n| !n.trim().is_empty());
    let name = match given {
        Some(text) if expr::has_expression(&text) => expr::interpolate(&text, env).unwrap_or(text),
        other => {
            let base = other.unwrap_or_else(|| key.to_owned());
            match combo {
                Some(pairs) if !pairs.is_empty() => {
                    let values: Vec<String> = pairs.iter().map(|(_, v)| expr::stringify(v)).collect();
                    format!("{base} ({})", values.join(", "))
                }
                _ => base,
            }
        }
    };
    truncate(name)
}

fn runs_on(node: Option<&Node>, env: &Env) -> Vec<String> {
    let raw: Vec<String> = match node {
        Some(Node::Map(_)) => node
            .and_then(|n| n.get("labels"))
            .map(Node::string_list)
            .unwrap_or_default(),
        Some(n) => n.string_list(),
        None => Vec::new(),
    };
    let mut labels = Vec::new();
    for text in raw {
        if !expr::has_expression(&text) {
            labels.push(text);
            continue;
        }
        match expr::interpolate_value(&text, env) {
            Ok(Value::Array(items)) => labels.extend(items.iter().map(expr::stringify)),
            Ok(other) => labels.push(expr::stringify(&other)),
            Err(_) => labels.push(text),
        }
    }
    labels.retain(|l| !l.trim().is_empty());
    labels
}

enum MatrixError {
    /// The matrix needs values only a runner has; the job stays one job.
    Dynamic,
    Invalid(String),
}

type Combo = Vec<(String, Value)>;

/// The combinations of `strategy.matrix`; `[None]` for a job without a matrix.
fn expand_matrix(strategy: Option<&Node>, env: &Env) -> Result<Vec<Option<Combo>>, MatrixError> {
    let Some(matrix) = strategy.and_then(|s| s.get("matrix")) else {
        return Ok(vec![None]);
    };
    // The whole matrix may be an expression.
    let owned;
    let matrix = if let Node::Str(text) = matrix {
        if !expr::has_expression(text) {
            return Err(MatrixError::Invalid(
                "`matrix` is a string without an expression".into(),
            ));
        }
        match expr::interpolate_value(text, env) {
            Ok(value) => {
                owned = Node::from_json(&value);
                &owned
            }
            Err(ExprError::Unavailable(_)) => return Err(MatrixError::Dynamic),
            Err(other) => return Err(MatrixError::Invalid(other.to_string())),
        }
    } else {
        matrix
    };
    let Node::Map(entries) = matrix else {
        return Err(MatrixError::Invalid("`matrix` is not a mapping".into()));
    };
    let mut axes: Vec<(String, Vec<Value>)> = Vec::new();
    let mut includes: Vec<Value> = Vec::new();
    let mut excludes: Vec<Value> = Vec::new();
    for (key, value) in entries {
        let items = match value {
            Node::Str(text) if expr::has_expression(text) => match expr::interpolate_value(text, env) {
                Ok(Value::Array(items)) => items,
                Ok(_) => return Err(MatrixError::Invalid(format!("`{key}` of the matrix is no list"))),
                Err(ExprError::Unavailable(_)) => return Err(MatrixError::Dynamic),
                Err(other) => return Err(MatrixError::Invalid(other.to_string())),
            },
            Node::Seq(items) => items.iter().map(Node::to_json).collect(),
            Node::Map(_) if key == "include" || key == "exclude" => vec![value.to_json()],
            _ => return Err(MatrixError::Invalid(format!("`{key}` of the matrix is no list"))),
        };
        match key.as_str() {
            "include" => includes = items,
            "exclude" => excludes = items,
            _ => axes.push((key.clone(), items)),
        }
    }
    let originals: Vec<&str> = axes.iter().map(|(k, _)| k.as_str()).collect();
    // The product of the axes, the first axis outermost.
    let mut combos: Vec<Combo> = Vec::new();
    if !axes.is_empty() && axes.iter().all(|(_, values)| !values.is_empty()) {
        combos.push(Vec::new());
        for (key, values) in &axes {
            let mut next = Vec::with_capacity(combos.len() * values.len());
            for combo in &combos {
                for value in values {
                    let mut grown = combo.clone();
                    grown.push((key.clone(), value.clone()));
                    next.push(grown);
                    if next.len() > JOBS_MAX * 4 {
                        return Err(MatrixError::Invalid(format!(
                            "the matrix has more than {JOBS_MAX} combinations"
                        )));
                    }
                }
            }
            combos = next;
        }
    }
    combos.retain(|combo| {
        !excludes.iter().any(|exclude| {
            exclude.as_object().is_some_and(|map| {
                !map.is_empty()
                    && map
                        .iter()
                        .all(|(k, v)| combo.iter().any(|(ck, cv)| ck == k && same_value(cv, v)))
            })
        })
    });
    let mut extra: Vec<Combo> = Vec::new();
    for include in &includes {
        let Some(map) = include.as_object() else {
            return Err(MatrixError::Invalid(
                "an `include` of the matrix is no mapping".into(),
            ));
        };
        let mut matched = false;
        for combo in &mut combos {
            // Added to a combination when no key of an original axis would change.
            let fits = map
                .iter()
                .filter(|(k, _)| originals.contains(&k.as_str()))
                .all(|(k, v)| combo.iter().any(|(ck, cv)| ck == k && same_value(cv, v)));
            if fits {
                matched = true;
                for (k, v) in map {
                    if let Some(slot) = combo.iter_mut().find(|(ck, _)| ck == k) {
                        slot.1 = v.clone();
                    } else {
                        combo.push((k.clone(), v.clone()));
                    }
                }
            }
        }
        if !matched {
            extra.push(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        }
    }
    combos.extend(extra);
    if combos.len() > JOBS_MAX {
        return Err(MatrixError::Invalid(format!(
            "the matrix has more than {JOBS_MAX} combinations"
        )));
    }
    if combos.is_empty() {
        return Err(MatrixError::Invalid("the matrix has no combination".into()));
    }
    Ok(combos.into_iter().map(Some).collect())
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn context() -> PlanContext {
        PlanContext {
            github: json!({"event_name": "push", "ref": "refs/heads/main", "ref_name": "main", "repository": "alice/demo"}),
            vars: BTreeMap::from([("PYTHON".to_owned(), "3.12".to_owned())]),
            inputs: Value::Null,
        }
    }

    fn plan(yaml: &str) -> Plan {
        Workflow::parse(".gitea/workflows/ci.yml", yaml)
            .unwrap()
            .plan(&context())
            .unwrap()
    }

    fn names(plan: &Plan) -> Vec<&str> {
        plan.jobs.iter().map(|j| j.name.as_str()).collect()
    }

    #[test]
    fn jobs_keep_their_order_needs_and_runner_labels() {
        let p = plan(
            "name: CI\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n  test:\n    name: Unit tests\n    needs: build\n    runs-on: [self-hosted, linux]\n    timeout-minutes: 15\n    steps:\n      - run: make test\n  deploy:\n    needs: [build, test]\n    runs-on: ${{ vars.PYTHON == '3.12' && 'big' || 'small' }}\n    if: github.ref == 'refs/heads/main'\n    steps:\n      - run: ./deploy\n",
        );
        assert_eq!(names(&p), ["build", "Unit tests", "deploy"]);
        assert_eq!(p.jobs[1].needs, ["build"]);
        assert_eq!(p.jobs[1].runs_on, ["self-hosted", "linux"]);
        assert_eq!(p.jobs[1].timeout_minutes, 15);
        assert_eq!(p.jobs[2].needs, ["build", "test"]);
        assert_eq!(p.jobs[2].runs_on, ["big"]);
        assert!(p.jobs[2].has_condition && !p.jobs[2].skipped);
        assert!(!p.jobs[0].has_condition);
    }

    #[test]
    fn the_payload_is_a_workflow_with_exactly_one_job() {
        let p = plan(
            "name: CI\non:\n  push:\n    branches: [main]\nenv:\n  A: '1'\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: one\n  b:\n    runs-on: y\n    steps:\n      - run: two\n",
        );
        let reread = Node::parse(&p.jobs[1].payload).unwrap();
        assert_eq!(reread.get("name").unwrap().as_str(), Some("CI"));
        assert_eq!(reread.get("env").unwrap().get("A").unwrap().as_str(), Some("1"));
        assert!(reread.get("on").unwrap().get("push").is_some());
        let jobs = reread.get("jobs").unwrap().as_map().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].0, "b");
        assert_eq!(
            jobs[0].1.get("name").unwrap().as_str(),
            Some("b"),
            "the name is written out"
        );
        assert_eq!(jobs[0].1.get("steps").unwrap().as_seq().unwrap().len(), 1);
    }

    #[test]
    fn a_matrix_makes_one_job_per_combination() {
        let p = plan(
            "on: push\njobs:\n  t:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      fail-fast: false\n      matrix:\n        os: [linux, mac]\n        node: [16, 18]\n    steps:\n      - run: echo ${{ matrix.node }}\n",
        );
        assert_eq!(
            names(&p),
            ["t (linux, 16)", "t (linux, 18)", "t (mac, 16)", "t (mac, 18)"]
        );
        assert_eq!(p.jobs[2].runs_on, ["mac"]);
        let job = Node::parse(&p.jobs[3].payload).unwrap();
        let t = job.get("jobs").unwrap().get("t").unwrap();
        let strategy = t.get("strategy").unwrap();
        assert_eq!(strategy.get("fail-fast"), Some(&Node::Bool(false)));
        assert_eq!(
            strategy.get("matrix").unwrap().to_json_text(),
            r#"{"os":["mac"],"node":[18]}"#
        );
        // The steps still carry the expression for the runner to fill in.
        assert!(job.to_json_text().contains("${{ matrix.node }}"));
    }

    #[test]
    fn include_and_exclude_follow_github() {
        let p = plan(
            "on: push\njobs:\n  t:\n    runs-on: x\n    strategy:\n      matrix:\n        os: [a, b]\n        v: [1, 2]\n        exclude:\n          - os: a\n            v: 2\n        include:\n          - os: b\n            extra: yes\n          - os: c\n            v: 9\n    steps: []\n",
        );
        // a/1, b/1 (+extra), b/2 (+extra), then the include that fits nothing.
        assert_eq!(
            names(&p),
            ["t (a, 1)", "t (b, 1, yes)", "t (b, 2, yes)", "t (c, 9)"]
        );
        let only_include = plan(
            "on: push\njobs:\n  t:\n    runs-on: x\n    strategy:\n      matrix:\n        include:\n          - n: 1\n          - n: 2\n    steps: []\n",
        );
        assert_eq!(names(&only_include), ["t (1)", "t (2)"]);
    }

    #[test]
    fn matrix_values_may_come_from_expressions_and_names_from_templates() {
        let p = plan(
            "on: push\njobs:\n  t:\n    name: py ${{ matrix.py }} on ${{ matrix.os }}\n    runs-on: x\n    strategy:\n      matrix:\n        py: ${{ fromJSON('[\"3.11\", \"3.12\"]') }}\n        os: [a]\n    steps: []\n",
        );
        assert_eq!(names(&p), ["py 3.11 on a", "py 3.12 on a"]);
        // A matrix that needs the outputs of another job stays one job, as written.
        let dynamic = plan(
            "on: push\njobs:\n  a:\n    runs-on: x\n    steps: []\n  t:\n    needs: a\n    runs-on: x\n    strategy:\n      matrix: ${{ fromJSON(needs.a.outputs.m) }}\n    steps: []\n",
        );
        assert_eq!(names(&dynamic), ["a", "t"]);
        let big = (0..20).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let yaml = format!(
            "on: push\njobs:\n  t:\n    runs-on: x\n    strategy:\n      matrix:\n        a: [{big}]\n        b: [{big}]\n    steps: []\n"
        );
        assert!(Workflow::parse("w.yml", &yaml).unwrap().plan(&context()).is_err());
    }

    #[test]
    fn a_condition_that_is_false_for_the_event_skips_the_job() {
        let p = plan(
            "on: push\njobs:\n  a:\n    runs-on: x\n    if: github.event_name == 'pull_request'\n    steps: []\n  b:\n    runs-on: x\n    if: ${{ github.event_name == 'push' }}\n    steps: []\n  c:\n    runs-on: x\n    needs: [a]\n    if: always()\n    steps: []\n  d:\n    runs-on: x\n    if: false\n    steps: []\n",
        );
        assert_eq!(
            p.jobs.iter().map(|j| j.skipped).collect::<Vec<_>>(),
            [true, false, false, true]
        );
        assert!(p.jobs.iter().all(|j| j.has_condition));
    }

    #[test]
    fn concurrency_and_run_name() {
        let p = plan(
            "on: push\nrun-name: Build of ${{ github.ref_name }}\nconcurrency:\n  group: ci-${{ github.ref }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: x\n    steps: []\n",
        );
        assert_eq!(p.run_name.as_deref(), Some("Build of main"));
        assert_eq!(
            p.concurrency,
            Some(Concurrency {
                group: "ci-refs/heads/main".to_owned(),
                cancel_in_progress: true
            })
        );
        let short = plan("on: push\nconcurrency: deploy\njobs:\n  a:\n    runs-on: x\n    steps: []\n");
        assert_eq!(
            short.concurrency,
            Some(Concurrency {
                group: "deploy".to_owned(),
                cancel_in_progress: false
            })
        );
        assert_eq!(
            plan("on: push\njobs:\n  a:\n    runs-on: x\n    steps: []\n").concurrency,
            None
        );
    }

    #[test]
    fn broken_workflows_are_refused_with_a_reason() {
        let bad = |yaml: &str| Workflow::parse("w.yml", yaml).unwrap_err().to_string();
        assert!(bad("jobs:\n  a:\n    runs-on: x\n").contains("no `on`"));
        assert!(bad("on: push\n").contains("no `jobs`"));
        assert!(bad("on: push\njobs:\n  a:\n    steps: []\n").contains("no `runs-on`"));
        assert!(bad("on: push\njobs:\n  a:\n    runs-on: x\n    needs: b\n").contains("does not exist"));
        assert!(
            bad("on: push\njobs:\n  a:\n    runs-on: x\n    needs: b\n  b:\n    runs-on: x\n    needs: a\n")
                .contains("needs itself")
        );
        assert!(bad("on: push\njobs:\n  a: 1\n").contains("not a mapping"));
        assert!(bad("- a\n").contains("mapping"));
        assert!(
            bad("on: push\njobs:\n  a:\n    uses: ./.gitea/workflows/x.yml\n")
                .contains("no job a runner can take")
        );
    }

    #[test]
    fn the_name_falls_back_to_the_file_name() {
        let w = Workflow::parse(
            ".gitea/workflows/build.yaml",
            "on: push\njobs:\n  a:\n    runs-on: x\n",
        )
        .unwrap();
        assert_eq!(w.name, "build.yaml");
    }
}
