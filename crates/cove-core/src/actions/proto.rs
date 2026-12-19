//! The runner protocol (E22.1): the protobuf messages of `runner.v1.RunnerService` and the five calls,
//! as the Connect protocol carries them (a POST per call, the body is the message).
//!
//! Provenance: the field numbers and names are those of Gitea's `actions-proto-def`
//! (`proto/runner/v1/messages.proto`, MIT). The wire codec below is written here: varints, length
//! delimited fields and the well-known types `Timestamp` and `Struct`. Unknown fields are skipped, so a
//! newer runner works with an older server.
//!
//! [`handle_runner_call`] is the whole server side of the protocol: the HTTP layer hands it the method
//! name, the three headers and the body and gets the response body or an [`Error`] back.

use std::collections::BTreeMap;
use std::io::Read;

use cove_store::Timestamp;
use serde_json::{Map, Number, Value};

use super::runners::{self, RegisterRunner, RegisteredRunner, Runner, RunnerAuth, RunnerStatus};
use super::tasks::{
    FetchedTask, LogRow, LogUpload, StepReport, TaskNeed, TaskPayload, TaskReport, TaskResult, TaskUpdated,
};
use crate::ctx::Ctx;
use crate::error::{Error, codes};

/// The path of the service: the HTTP layer routes `/api/actions/<SERVICE>/<method>`.
pub const SERVICE: &str = "runner.v1.RunnerService";
/// The ping service newer runners call before they register (`/api/actions/<PING_SERVICE>/Ping`).
pub const PING_SERVICE: &str = "ping.v1.PingService";
/// The biggest request body the server reads (compressed and decompressed).
pub const BODY_MAX: usize = 16 * 1024 * 1024;

/// A message that does not follow the protobuf wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed protobuf message")]
pub struct WireError;

impl From<WireError> for Error {
    fn from(_: WireError) -> Self {
        Error::invalid("body", codes::INVALID)
    }
}

// ---- wire primitives ----

/// Appends protobuf fields to a buffer.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn tag(&mut self, field: u32, wire: u8) {
        self.varint(u64::from(field) << 3 | u64::from(wire));
    }
    fn int(&mut self, field: u32, v: i64) {
        if v != 0 {
            self.tag(field, 0);
            self.varint(v as u64);
        }
    }
    fn flag(&mut self, field: u32, v: bool) {
        if v {
            self.tag(field, 0);
            self.varint(1);
        }
    }
    fn str(&mut self, field: u32, v: &str) {
        if !v.is_empty() {
            self.bytes_always(field, v.as_bytes());
        }
    }
    fn bytes_always(&mut self, field: u32, v: &[u8]) {
        self.tag(field, 2);
        self.varint(v.len() as u64);
        self.0.extend_from_slice(v);
    }
    fn strs(&mut self, field: u32, v: &[String]) {
        for s in v {
            self.bytes_always(field, s.as_bytes());
        }
    }
    fn map(&mut self, field: u32, v: &BTreeMap<String, String>) {
        for (k, val) in v {
            let mut entry = Out::default();
            entry.bytes_always(1, k.as_bytes());
            entry.bytes_always(2, val.as_bytes());
            self.bytes_always(field, &entry.0);
        }
    }
}

#[derive(Clone, Copy)]
enum Val<'a> {
    Varint(u64),
    Fixed64(u64),
    Len(&'a [u8]),
    Fixed32,
}

impl<'a> Val<'a> {
    fn int(self) -> i64 {
        match self {
            Val::Varint(v) | Val::Fixed64(v) => v as i64,
            _ => 0,
        }
    }
    fn len(self) -> &'a [u8] {
        match self {
            Val::Len(b) => b,
            _ => &[],
        }
    }
    fn text(self) -> String {
        String::from_utf8_lossy(self.len()).into_owned()
    }
}

/// Reads the fields of a message.
struct Fields<'a> {
    buf: &'a [u8],
}

impl<'a> Fields<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    fn varint(&mut self) -> Result<u64, WireError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let (&byte, rest) = self.buf.split_first().ok_or(WireError)?;
            self.buf = rest;
            if shift == 63 && byte > 1 {
                return Err(WireError);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(WireError)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.buf.len() < n {
            return Err(WireError);
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u32, Val<'a>), WireError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.buf.is_empty() {
            return None;
        }
        Some((|| {
            let key = self.varint()?;
            let field = u32::try_from(key >> 3).map_err(|_| WireError)?;
            let value = match key & 7 {
                0 => Val::Varint(self.varint()?),
                1 => Val::Fixed64(u64::from_le_bytes(
                    self.take(8)?.try_into().map_err(|_| WireError)?,
                )),
                2 => {
                    let len = usize::try_from(self.varint()?).map_err(|_| WireError)?;
                    Val::Len(self.take(len)?)
                }
                5 => {
                    self.take(4)?;
                    Val::Fixed32
                }
                _ => return Err(WireError),
            };
            Ok((field, value))
        })())
    }
}

fn map_entry(bytes: &[u8]) -> Result<(String, &[u8]), WireError> {
    let mut key = String::new();
    let mut value: &[u8] = &[];
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        match n {
            1 => key = v.text(),
            2 => value = v.len(),
            _ => {}
        }
    }
    Ok((key, value))
}

fn string_map(into: &mut BTreeMap<String, String>, bytes: &[u8]) -> Result<(), WireError> {
    let (key, value) = map_entry(bytes)?;
    into.insert(key, String::from_utf8_lossy(value).into_owned());
    Ok(())
}

// ---- well-known types ----

fn put_timestamp(out: &mut Out, field: u32, at: Option<Timestamp>) {
    if let Some(at) = at {
        let ms = at.as_unix_millis();
        let mut t = Out::default();
        t.int(1, ms.div_euclid(1000));
        t.int(2, ms.rem_euclid(1000) * 1_000_000);
        out.bytes_always(field, &t.0);
    }
}

fn read_timestamp(bytes: &[u8]) -> Result<Option<Timestamp>, WireError> {
    let (mut seconds, mut nanos) = (0i64, 0i64);
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        match n {
            1 => seconds = v.int(),
            2 => nanos = v.int(),
            _ => {}
        }
    }
    // The zero value (no time) stays none.
    if seconds == 0 && nanos == 0 {
        return Ok(None);
    }
    Ok(Some(Timestamp::from_unix_millis(
        seconds.saturating_mul(1000).saturating_add(nanos / 1_000_000),
    )))
}

fn put_value(value: &Value) -> Out {
    let mut out = Out::default();
    match value {
        Value::Null => {
            out.tag(1, 0);
            out.varint(0);
        }
        Value::Bool(b) => {
            out.tag(4, 0);
            out.varint(u64::from(*b));
        }
        Value::Number(n) => {
            out.tag(2, 1);
            out.0.extend_from_slice(&n.as_f64().unwrap_or(0.0).to_le_bytes());
        }
        Value::String(s) => out.bytes_always(3, s.as_bytes()),
        Value::Array(items) => {
            let mut list = Out::default();
            for item in items {
                list.bytes_always(1, &put_value(item).0);
            }
            out.bytes_always(6, &list.0);
        }
        Value::Object(map) => out.bytes_always(5, &put_struct(map).0),
    }
    out
}

fn put_struct(map: &Map<String, Value>) -> Out {
    let mut out = Out::default();
    for (key, value) in map {
        let mut entry = Out::default();
        entry.bytes_always(1, key.as_bytes());
        entry.bytes_always(2, &put_value(value).0);
        out.bytes_always(1, &entry.0);
    }
    out
}

fn read_value(bytes: &[u8], depth: u32) -> Result<Value, WireError> {
    if depth > 32 {
        return Err(WireError);
    }
    let mut value = Value::Null;
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        value = match (n, v) {
            (1, _) => Value::Null,
            (2, Val::Fixed64(bits)) => Number::from_f64(f64::from_bits(bits)).map_or(Value::Null, |n| {
                // Whole numbers come back as integers, like the JSON the runner sent.
                let f = n.as_f64().unwrap_or(0.0);
                if f.fract() == 0.0 && f.abs() < 9.0e15 {
                    Value::Number(Number::from(f as i64))
                } else {
                    Value::Number(n)
                }
            }),
            (3, v) => Value::String(v.text()),
            (4, v) => Value::Bool(v.int() != 0),
            (5, v) => read_struct(v.len(), depth + 1)?,
            (6, v) => {
                let mut items = Vec::new();
                for item in Fields::new(v.len()) {
                    let (m, w) = item?;
                    if m == 1 {
                        items.push(read_value(w.len(), depth + 1)?);
                    }
                }
                Value::Array(items)
            }
            _ => value,
        };
    }
    Ok(value)
}

fn read_struct(bytes: &[u8], depth: u32) -> Result<Value, WireError> {
    let mut map = Map::new();
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        if n == 1 {
            let (key, value) = map_entry(v.len())?;
            map.insert(key, read_value(value, depth + 1)?);
        }
    }
    Ok(Value::Object(map))
}

// ---- messages ----

fn put_step(out: &mut Out, field: u32, step: &StepReport) {
    let mut s = Out::default();
    s.int(1, step.id);
    s.int(2, i64::from(step.result.to_proto()));
    put_timestamp(&mut s, 3, step.started_at);
    put_timestamp(&mut s, 4, step.stopped_at);
    s.int(5, step.log_index);
    s.int(6, step.log_length);
    s.str(7, &step.name);
    s.int(8, i64::from(step.stage));
    s.int(9, step.number);
    out.bytes_always(field, &s.0);
}

fn read_step(bytes: &[u8]) -> Result<StepReport, WireError> {
    let mut step = StepReport::default();
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        match n {
            1 => step.id = v.int(),
            2 => step.result = TaskResult::from_proto(v.int() as i32),
            3 => step.started_at = read_timestamp(v.len())?,
            4 => step.stopped_at = read_timestamp(v.len())?,
            5 => step.log_index = v.int(),
            6 => step.log_length = v.int(),
            7 => step.name = v.text(),
            8 => step.stage = v.int() as i32,
            9 => step.number = v.int(),
            _ => {}
        }
    }
    Ok(step)
}

fn put_task_state(out: &mut Out, field: u32, id: i64, result: TaskResult, report: Option<&TaskReport>) {
    let mut s = Out::default();
    s.int(1, id);
    s.int(2, i64::from(result.to_proto()));
    if let Some(report) = report {
        put_timestamp(&mut s, 3, report.started_at);
        put_timestamp(&mut s, 4, report.stopped_at);
        for step in &report.steps {
            put_step(&mut s, 5, step);
        }
        for step in &report.reported_steps {
            put_step(&mut s, 6, step);
        }
    }
    out.bytes_always(field, &s.0);
}

/// A request of the runner, decoded.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RunnerRequest {
    /// `Register`.
    Register(RegisterRunner),
    /// `Declare`: version, labels, capabilities.
    Declare(String, Vec<String>, Vec<String>),
    /// `FetchTask`: the `tasks_version` the runner knows.
    FetchTask(i64),
    /// `UpdateTask`.
    UpdateTask(TaskReport),
    /// `UpdateLog`.
    UpdateLog(LogUpload),
}

impl RunnerRequest {
    /// The name of the call.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Register(_) => "Register",
            Self::Declare(..) => "Declare",
            Self::FetchTask(_) => "FetchTask",
            Self::UpdateTask(_) => "UpdateTask",
            Self::UpdateLog(_) => "UpdateLog",
        }
    }

    /// Encodes the request (what a runner sends; the tests' fake runner uses it).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out::default();
        match self {
            Self::Register(r) => {
                out.str(1, &r.name);
                out.str(2, &r.token);
                out.str(5, &r.version);
                out.strs(6, &r.labels);
                out.flag(7, r.ephemeral);
                out.strs(8, &r.capabilities);
            }
            Self::Declare(version, labels, capabilities) => {
                out.str(1, version);
                out.strs(2, labels);
                out.strs(3, capabilities);
            }
            Self::FetchTask(version) => out.int(1, *version),
            Self::UpdateTask(report) => {
                put_task_state(&mut out, 1, report.id, report.result, Some(report));
                out.map(2, &report.outputs);
            }
            Self::UpdateLog(upload) => {
                out.int(1, upload.task_id);
                out.int(2, upload.index);
                for row in &upload.rows {
                    let mut r = Out::default();
                    put_timestamp(&mut r, 1, row.time);
                    r.str(2, &row.content);
                    out.bytes_always(3, &r.0);
                }
                out.flag(4, upload.no_more);
            }
        }
        out.0
    }

    /// Decodes the request of the call `method`; `None` for a method the service does not have.
    pub fn decode(method: &str, bytes: &[u8]) -> Result<Option<Self>, WireError> {
        Ok(Some(match method {
            "Register" => {
                let mut r = RegisterRunner::default();
                let (mut labels, mut legacy) = (Vec::new(), Vec::new());
                for field in Fields::new(bytes) {
                    let (n, v) = field?;
                    match n {
                        1 => r.name = v.text(),
                        2 => r.token = v.text(),
                        // `agent_labels` and `custom_labels` of runners before `labels` existed.
                        3 | 4 => legacy.push(v.text()),
                        5 => r.version = v.text(),
                        6 => labels.push(v.text()),
                        7 => r.ephemeral = v.int() != 0,
                        8 => r.capabilities.push(v.text()),
                        _ => {}
                    }
                }
                r.labels = if labels.is_empty() { legacy } else { labels };
                Self::Register(r)
            }
            "Declare" => {
                let (mut version, mut labels, mut caps) = (String::new(), Vec::new(), Vec::new());
                for field in Fields::new(bytes) {
                    let (n, v) = field?;
                    match n {
                        1 => version = v.text(),
                        2 => labels.push(v.text()),
                        3 => caps.push(v.text()),
                        _ => {}
                    }
                }
                Self::Declare(version, labels, caps)
            }
            "FetchTask" => {
                let mut version = 0;
                for field in Fields::new(bytes) {
                    let (n, v) = field?;
                    if n == 1 {
                        version = v.int();
                    }
                }
                Self::FetchTask(version)
            }
            "UpdateTask" => {
                let mut report = TaskReport::default();
                for field in Fields::new(bytes) {
                    let (n, v) = field?;
                    match n {
                        1 => {
                            for f in Fields::new(v.len()) {
                                let (m, w) = f?;
                                match m {
                                    1 => report.id = w.int(),
                                    2 => report.result = TaskResult::from_proto(w.int() as i32),
                                    3 => report.started_at = read_timestamp(w.len())?,
                                    4 => report.stopped_at = read_timestamp(w.len())?,
                                    5 => report.steps.push(read_step(w.len())?),
                                    6 => report.reported_steps.push(read_step(w.len())?),
                                    _ => {}
                                }
                            }
                        }
                        2 => {
                            let (key, value) = map_entry(v.len())?;
                            report
                                .outputs
                                .insert(key, String::from_utf8_lossy(value).into_owned());
                        }
                        _ => {}
                    }
                }
                Self::UpdateTask(report)
            }
            "UpdateLog" => {
                let mut upload = LogUpload::default();
                for field in Fields::new(bytes) {
                    let (n, v) = field?;
                    match n {
                        1 => upload.task_id = v.int(),
                        2 => upload.index = v.int(),
                        3 => {
                            let mut row = LogRow::default();
                            for f in Fields::new(v.len()) {
                                let (m, w) = f?;
                                match m {
                                    1 => row.time = read_timestamp(w.len())?,
                                    2 => row.content = w.text(),
                                    _ => {}
                                }
                            }
                            upload.rows.push(row);
                        }
                        4 => upload.no_more = v.int() != 0,
                        _ => {}
                    }
                }
                Self::UpdateLog(upload)
            }
            _ => return Ok(None),
        }))
    }
}

/// The runner as the protocol shows it. `secret` is the token, only in the answer to `Register`.
fn put_runner(out: &mut Out, field: u32, runner: &Runner, secret: &str) {
    let mut r = Out::default();
    r.int(1, runner.id.get());
    r.str(2, &runner.uuid);
    r.str(3, secret);
    r.str(4, &runner.name);
    r.int(
        5,
        match runner.status {
            RunnerStatus::Idle => 1,
            RunnerStatus::Active => 2,
            RunnerStatus::Offline => 3,
        },
    );
    r.str(8, &runner.version);
    r.strs(9, &runner.labels);
    r.flag(10, runner.ephemeral);
    out.bytes_always(field, &r.0);
}

/// The runner message of an answer, decoded (for a runner client).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunnerMessage {
    /// The id.
    pub id: i64,
    /// The uuid.
    pub uuid: String,
    /// The secret (only after `Register`).
    pub token: String,
    /// The name.
    pub name: String,
    /// The labels.
    pub labels: Vec<String>,
}

/// Decodes the answer to `Register` or `Declare`.
pub fn decode_runner_response(bytes: &[u8]) -> Result<RunnerMessage, WireError> {
    let mut out = RunnerMessage::default();
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        if n == 1 {
            for f in Fields::new(v.len()) {
                let (m, w) = f?;
                match m {
                    1 => out.id = w.int(),
                    2 => out.uuid = w.text(),
                    3 => out.token = w.text(),
                    4 => out.name = w.text(),
                    9 => out.labels.push(w.text()),
                    _ => {}
                }
            }
        }
    }
    Ok(out)
}

/// Encodes the answer to `FetchTask`.
pub fn encode_fetch_response(fetched: &FetchedTask) -> Vec<u8> {
    let mut out = Out::default();
    if let Some(task) = &fetched.task {
        let mut t = Out::default();
        t.int(1, task.id);
        t.bytes_always(2, &task.workflow_payload);
        if let Value::Object(map) = &task.context {
            t.bytes_always(3, &put_struct(map).0);
        }
        t.map(4, &task.secrets);
        for (name, need) in &task.needs {
            let mut n = Out::default();
            n.map(1, &need.outputs);
            n.int(2, i64::from(need.result.to_proto()));
            let mut entry = Out::default();
            entry.bytes_always(1, name.as_bytes());
            entry.bytes_always(2, &n.0);
            t.bytes_always(6, &entry.0);
        }
        t.map(7, &task.vars);
        out.bytes_always(1, &t.0);
    }
    out.int(2, fetched.tasks_version);
    out.0
}

/// Decodes the answer to `FetchTask` (for a runner client).
pub fn decode_fetch_response(bytes: &[u8]) -> Result<FetchedTask, WireError> {
    let mut fetched = FetchedTask::default();
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        match n {
            1 => {
                let mut task = TaskPayload {
                    context: Value::Null,
                    ..TaskPayload::default()
                };
                for f in Fields::new(v.len()) {
                    let (m, w) = f?;
                    match m {
                        1 => task.id = w.int(),
                        2 => task.workflow_payload = w.len().to_vec(),
                        3 => task.context = read_struct(w.len(), 0)?,
                        4 => string_map(&mut task.secrets, w.len())?,
                        6 => {
                            let (name, value) = map_entry(w.len())?;
                            let mut need = TaskNeed::default();
                            for g in Fields::new(value) {
                                let (k, x) = g?;
                                match k {
                                    1 => string_map(&mut need.outputs, x.len())?,
                                    2 => need.result = TaskResult::from_proto(x.int() as i32),
                                    _ => {}
                                }
                            }
                            task.needs.insert(name, need);
                        }
                        7 => string_map(&mut task.vars, w.len())?,
                        _ => {}
                    }
                }
                fetched.task = Some(task);
            }
            2 => fetched.tasks_version = v.int(),
            _ => {}
        }
    }
    Ok(fetched)
}

fn encode_update_task_response(updated: &TaskUpdated) -> Vec<u8> {
    let mut out = Out::default();
    put_task_state(&mut out, 1, updated.id, updated.result, None);
    out.strs(2, &updated.sent_outputs);
    out.0
}

/// Decodes the answer to `UpdateTask`: the task, its result as the server has it and the outputs known.
pub fn decode_update_task_response(bytes: &[u8]) -> Result<TaskUpdated, WireError> {
    let mut updated = TaskUpdated::default();
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        match n {
            1 => {
                for f in Fields::new(v.len()) {
                    let (m, w) = f?;
                    match m {
                        1 => updated.id = w.int(),
                        2 => updated.result = TaskResult::from_proto(w.int() as i32),
                        _ => {}
                    }
                }
            }
            2 => updated.sent_outputs.push(v.text()),
            _ => {}
        }
    }
    Ok(updated)
}

/// Decodes the answer to `UpdateLog`: the index up to which the server has the log.
pub fn decode_update_log_response(bytes: &[u8]) -> Result<i64, WireError> {
    let mut ack = 0;
    for field in Fields::new(bytes) {
        let (n, v) = field?;
        if n == 1 {
            ack = v.int();
        }
    }
    Ok(ack)
}

/// The answer of `ping.v1.PingService/Ping`: `PingRequest{data = 1}` in, `PingResponse{data = 1}` out with
/// the text `Hello, <data>!` (what Gitea answers; the runner only checks that the call succeeds).
///
/// # Errors
/// `Invalid` for a body that is no message.
pub fn handle_ping(body: &[u8]) -> Result<Vec<u8>, Error> {
    let mut data = String::new();
    for field in Fields::new(body) {
        let (number, value) = field.map_err(|_| Error::invalid("body", codes::INVALID))?;
        if number == 1 {
            data = value.text();
        }
    }
    let mut out = Out::default();
    out.str(1, &format!("Hello, {data}!"));
    Ok(out.0)
}

/// What the HTTP layer knows of a call.
#[derive(Clone, Copy, Debug)]
pub struct RunnerCall<'a> {
    /// The method name (`FetchTask`).
    pub method: &'a str,
    /// The header `x-runner-uuid`.
    pub uuid: Option<&'a str>,
    /// The header `x-runner-token`.
    pub token: Option<&'a str>,
    /// The request body.
    pub body: &'a [u8],
    /// The body is gzip-compressed (`Content-Encoding: gzip`).
    pub gzip: bool,
}

fn gunzip(body: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(body)
        .take(BODY_MAX as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| Error::invalid("body", codes::INVALID))?;
    if out.len() > BODY_MAX {
        return Err(Error::invalid("body", codes::TOO_LARGE));
    }
    Ok(out)
}

/// Serves one call of the runner protocol and returns the body of the answer.
///
/// `Register` is authorized by the registration token in the message; every other call by the runner's
/// uuid and secret. Errors: `NotFound` for a method the service does not have (or a task the runner may
/// not know), `Unauthenticated`, `Invalid` for a body that is no message.
pub async fn handle_runner_call(ctx: &Ctx, call: RunnerCall<'_>) -> Result<Vec<u8>, Error> {
    let unzipped;
    let body = if call.gzip {
        unzipped = gunzip(call.body)?;
        unzipped.as_slice()
    } else {
        call.body
    };
    if body.len() > BODY_MAX {
        return Err(Error::invalid("body", codes::TOO_LARGE));
    }
    let Some(request) = RunnerRequest::decode(call.method, body)? else {
        return Err(Error::NotFound);
    };
    if let RunnerRequest::Register(input) = request {
        let RegisteredRunner { runner, token } = runners::register_runner(ctx, input).await?;
        let mut out = Out::default();
        put_runner(&mut out, 1, &runner, &token);
        return Ok(out.0);
    }
    let auth: RunnerAuth =
        runners::authenticate_runner(ctx, call.uuid.unwrap_or(""), call.token.unwrap_or("")).await?;
    match request {
        RunnerRequest::Register(_) => unreachable!("handled above"),
        RunnerRequest::Declare(version, labels, capabilities) => {
            let runner = runners::declare_runner(ctx, &auth, &version, &labels, &capabilities).await?;
            let mut out = Out::default();
            put_runner(&mut out, 1, &runner, "");
            Ok(out.0)
        }
        RunnerRequest::FetchTask(known) => {
            let fetched = super::tasks::fetch_task(ctx, &auth, known).await?;
            Ok(encode_fetch_response(&fetched))
        }
        RunnerRequest::UpdateTask(report) => {
            let updated = super::tasks::update_task(ctx, &auth, report).await?;
            Ok(encode_update_task_response(&updated))
        }
        RunnerRequest::UpdateLog(upload) => {
            let ack = super::tasks::update_log(ctx, &auth, upload).await?;
            let mut out = Out::default();
            out.int(1, ack);
            Ok(out.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn varints_round_trip_with_negative_numbers() {
        let mut out = Out::default();
        out.int(1, -5);
        out.int(2, i64::MAX);
        out.int(3, 300);
        let mut fields = Fields::new(&out.0);
        assert_eq!(fields.next().unwrap().unwrap().1.int(), -5);
        assert_eq!(fields.next().unwrap().unwrap().1.int(), i64::MAX);
        assert_eq!(fields.next().unwrap().unwrap().1.int(), 300);
        assert!(fields.next().is_none());
    }

    #[test]
    fn truncated_and_oversized_input_is_refused() {
        assert!(Fields::new(&[0x0a, 0x05, b'a']).next().unwrap().is_err());
        assert!(Fields::new(&[0xff; 11]).next().unwrap().is_err());
        assert!(
            Fields::new(&[0x0b]).next().unwrap().is_err(),
            "start group is not supported"
        );
    }

    #[test]
    fn a_struct_round_trips_json() {
        let value = json!({"ref": "refs/heads/main", "run_id": "7", "n": 3, "ok": true, "none": null,
            "list": [1, "a", {"x": false}], "event": {"after": "abc"}});
        let Value::Object(map) = &value else {
            unreachable!()
        };
        let bytes = put_struct(map).0;
        assert_eq!(read_struct(&bytes, 0).unwrap(), value);
    }

    #[test]
    fn requests_round_trip_and_unknown_fields_are_skipped() {
        let register = RegisterRunner {
            name: "box".into(),
            token: "t".into(),
            version: "v0.2.11".into(),
            labels: vec!["ubuntu-latest:docker://node:20".into(), "self-hosted".into()],
            capabilities: vec!["cancelling".into()],
            ephemeral: true,
        };
        let mut bytes = RunnerRequest::Register(register.clone()).encode();
        // A field a later version added.
        let mut extra = Out::default();
        extra.str(99, "future");
        bytes.extend(extra.0);
        assert_eq!(
            RunnerRequest::decode("Register", &bytes).unwrap(),
            Some(RunnerRequest::Register(register))
        );
        let legacy = {
            let mut o = Out::default();
            o.str(1, "old");
            o.str(2, "t");
            o.str(3, "a");
            o.str(4, "b");
            o.0
        };
        let Some(RunnerRequest::Register(r)) = RunnerRequest::decode("Register", &legacy).unwrap() else {
            panic!()
        };
        assert_eq!(r.labels, vec!["a".to_owned(), "b".to_owned()]);

        let report = TaskReport {
            id: 12,
            result: TaskResult::Failure,
            started_at: Some(Timestamp::from_unix_millis(1_700_000_000_123)),
            stopped_at: Some(Timestamp::from_unix_millis(1_700_000_001_000)),
            steps: vec![StepReport {
                id: 0,
                result: TaskResult::Success,
                log_index: 3,
                log_length: 4,
                ..Default::default()
            }],
            reported_steps: vec![StepReport {
                id: 1,
                name: "Set up job".into(),
                stage: 1,
                ..Default::default()
            }],
            outputs: BTreeMap::from([("k".to_owned(), "v".to_owned())]),
        };
        let bytes = RunnerRequest::UpdateTask(report.clone()).encode();
        assert_eq!(
            RunnerRequest::decode("UpdateTask", &bytes).unwrap(),
            Some(RunnerRequest::UpdateTask(report))
        );
        assert_eq!(RunnerRequest::decode("Nope", &[]).unwrap(), None);
    }
}
