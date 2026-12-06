// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::PathBuf;

use tidefs_ublk_abi::{
    UBLK_IO_OP_DISCARD, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ, UBLK_IO_OP_WRITE,
    UBLK_IO_OP_WRITE_ZEROES,
};

pub const UBLK_COMPLETION_ARTIFACT_ENV: &str = "TIDEFS_UBLK_COMPLETION_ARTIFACT";
pub const UBLK_COMPLETION_ARTIFACT_MAX_COMPLETIONS_ENV: &str =
    "TIDEFS_UBLK_COMPLETION_ARTIFACT_MAX_COMPLETIONS";
pub const UBLK_COMPLETION_ARTIFACT_SCENARIO_ENV: &str = "TIDEFS_UBLK_COMPLETION_ARTIFACT_SCENARIO";
pub const UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP_ENV: &str =
    "TIDEFS_UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP";
pub const UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_RESULT_ENV: &str =
    "TIDEFS_UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_RESULT";
pub const UBLK_COMPLETION_ARTIFACT_DEFAULT_MAX_COMPLETIONS: usize = 512;
pub const UBLK_COMPLETION_ARTIFACT_DEFAULT_SCENARIO: &str = "qemu-ublk-smoke";
pub const UBLK_COMPLETION_ARTIFACT_EVIDENCE_CLASS: &str = "runtime-ublk-completion-artifact";
pub const UBLK_COMPLETION_ARTIFACT_CLAIM_ID: &str = "ublk.qid_tag.exactly_once_completion.v1";
pub const UBLK_COMPLETION_ARTIFACT_NON_CLAIMS: &[&str] = &[
    "bounded_qemu_runtime_row",
    "not_block_device_product_readiness",
    "not_release_or_production_readiness",
    "not_successor_or_comparator_evidence",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UblkCompletionOperationKind {
    Fetch,
    Read,
    Write,
    Flush,
    Discard,
    WriteZeroes,
    Unknown(u8),
    Release,
}

impl UblkCompletionOperationKind {
    #[must_use]
    pub const fn from_ublk_op(op: u8) -> Self {
        match op {
            UBLK_IO_OP_READ => Self::Read,
            UBLK_IO_OP_WRITE => Self::Write,
            UBLK_IO_OP_FLUSH => Self::Flush,
            UBLK_IO_OP_DISCARD => Self::Discard,
            UBLK_IO_OP_WRITE_ZEROES => Self::WriteZeroes,
            other => Self::Unknown(other),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Read => "read",
            Self::Write => "write",
            Self::Flush => "flush",
            Self::Discard => "discard",
            Self::WriteZeroes => "write_zeroes",
            Self::Unknown(_) => "unknown",
            Self::Release => "release",
        }
    }

    #[must_use]
    fn from_trace_str(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "flush" => Some(Self::Flush),
            "discard" => Some(Self::Discard),
            "write_zeroes" => Some(Self::WriteZeroes),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct UblkCompletionErrorInjection {
    operation_kind: UblkCompletionOperationKind,
    terminal_result: i32,
    consumed: bool,
}

impl UblkCompletionErrorInjection {
    fn from_env() -> Option<Self> {
        let operation_kind = env::var(UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP_ENV)
            .ok()
            .and_then(|value| UblkCompletionOperationKind::from_trace_str(value.trim()))?;
        let terminal_result = env::var(UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_RESULT_ENV)
            .ok()
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|result| *result < 0)
            .unwrap_or(-libc::EIO);
        Some(Self {
            operation_kind,
            terminal_result,
            consumed: false,
        })
    }

    fn maybe_inject(&mut self, operation_kind: UblkCompletionOperationKind, result: i32) -> i32 {
        if self.consumed || self.operation_kind != operation_kind || result < 0 {
            return result;
        }
        self.consumed = true;
        self.terminal_result
    }
}

#[derive(Clone, Debug)]
struct UblkCompletionTraceEvent {
    sequence: u64,
    qid: u16,
    tag: u16,
    generation_token: u64,
    operation_kind: UblkCompletionOperationKind,
    lifecycle_state: &'static str,
    terminal_result: Option<i32>,
    source: &'static str,
}

#[derive(Clone, Copy, Debug)]
struct UblkCompletionTraceEventInput {
    qid: u16,
    tag: u16,
    generation_token: u64,
    operation_kind: UblkCompletionOperationKind,
    lifecycle_state: &'static str,
    terminal_result: Option<i32>,
    source: &'static str,
}

#[derive(Clone, Copy, Debug)]
struct PendingCompletionCqe {
    generation_token: u64,
    operation_kind: UblkCompletionOperationKind,
    terminal_result: i32,
}

#[derive(Clone, Debug, Default)]
struct UblkCompletionSlotTrace {
    current_generation_token: u64,
    in_flight_generation_token: Option<u64>,
    in_flight_operation_kind: Option<UblkCompletionOperationKind>,
    pending_completion_cqe: Option<PendingCompletionCqe>,
    released: bool,
}

pub struct UblkCompletionTrace {
    path: Option<PathBuf>,
    scenario: String,
    nr_hw_queues: u16,
    queue_depth: u16,
    max_completed_requests: usize,
    completed_requests: usize,
    next_sequence: u64,
    slots: BTreeMap<(u16, u16), UblkCompletionSlotTrace>,
    events: Vec<UblkCompletionTraceEvent>,
    error_injection: Option<UblkCompletionErrorInjection>,
}

impl UblkCompletionTrace {
    #[must_use]
    pub fn from_env(nr_hw_queues: u16, queue_depth: u16) -> Self {
        let path = env::var_os(UBLK_COMPLETION_ARTIFACT_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let max_completed_requests = env::var(UBLK_COMPLETION_ARTIFACT_MAX_COMPLETIONS_ENV)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(UBLK_COMPLETION_ARTIFACT_DEFAULT_MAX_COMPLETIONS);
        let scenario = env::var(UBLK_COMPLETION_ARTIFACT_SCENARIO_ENV)
            .ok()
            .filter(|value| is_valid_scenario(value))
            .unwrap_or_else(|| UBLK_COMPLETION_ARTIFACT_DEFAULT_SCENARIO.to_string());
        let error_injection = UblkCompletionErrorInjection::from_env();

        Self {
            path,
            scenario,
            nr_hw_queues,
            queue_depth,
            max_completed_requests,
            completed_requests: 0,
            next_sequence: 1,
            slots: BTreeMap::new(),
            events: Vec::new(),
            error_injection,
        }
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.path.is_some()
    }

    pub fn maybe_inject_terminal_result(
        &mut self,
        operation_kind: UblkCompletionOperationKind,
        result: i32,
    ) -> i32 {
        self.error_injection.as_mut().map_or(result, |injection| {
            injection.maybe_inject(operation_kind, result)
        })
    }

    pub fn record_fetch_submitted(&mut self, qid: u16, tag: u16) {
        if !self.is_enabled() {
            return;
        }
        let generation_token = {
            let slot = self.slots.entry((qid, tag)).or_default();
            slot.current_generation_token
        };
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind: UblkCompletionOperationKind::Fetch,
            lifecycle_state: "fetch_submitted",
            terminal_result: None,
            source: "initial_fetch_req_submit",
        });
    }

    pub fn record_fetch_cqe_error(
        &mut self,
        qid: u16,
        tag: u16,
        is_commit_and_fetch: bool,
        result: i32,
    ) {
        if !self.is_enabled() {
            return;
        }
        let generation_token = self
            .slots
            .entry((qid, tag))
            .or_default()
            .current_generation_token;
        let (state, source) = if is_commit_and_fetch {
            ("completion_cqe_error", "commit_and_fetch_cqe")
        } else {
            ("fetch_cqe_error", "fetch_req_cqe")
        };
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind: UblkCompletionOperationKind::Fetch,
            lifecycle_state: state,
            terminal_result: Some(result),
            source,
        });
    }

    pub fn record_completion_cqe(&mut self, qid: u16, tag: u16) {
        if !self.is_enabled() {
            return;
        }
        let Some(slot) = self.slots.get_mut(&(qid, tag)) else {
            return;
        };
        let Some(pending) = slot.pending_completion_cqe.take() else {
            return;
        };
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token: pending.generation_token,
            operation_kind: pending.operation_kind,
            lifecycle_state: "completion_cqe",
            terminal_result: Some(pending.terminal_result),
            source: "commit_and_fetch_cqe",
        });
    }

    pub fn record_request_fetched(
        &mut self,
        qid: u16,
        tag: u16,
        operation_kind: UblkCompletionOperationKind,
        is_reissued_fetch: bool,
    ) {
        if !self.is_enabled() || self.completed_requests >= self.max_completed_requests {
            return;
        }
        let generation_token = {
            let slot = self.slots.entry((qid, tag)).or_default();
            slot.current_generation_token = slot.current_generation_token.saturating_add(1);
            slot.in_flight_generation_token = Some(slot.current_generation_token);
            slot.in_flight_operation_kind = Some(operation_kind);
            slot.current_generation_token
        };
        let state = if is_reissued_fetch {
            "request_reissued"
        } else {
            "request_fetched"
        };
        let source = if is_reissued_fetch {
            "commit_and_fetch_cqe"
        } else {
            "fetch_req_cqe"
        };
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind,
            lifecycle_state: state,
            terminal_result: None,
            source,
        });
    }

    pub fn record_completion_submitted(&mut self, qid: u16, tag: u16, result: i32) {
        if !self.is_enabled() {
            return;
        }
        let Some(slot) = self.slots.get_mut(&(qid, tag)) else {
            return;
        };
        let Some(generation_token) = slot.in_flight_generation_token.take() else {
            return;
        };
        let Some(operation_kind) = slot.in_flight_operation_kind.take() else {
            return;
        };
        slot.pending_completion_cqe = Some(PendingCompletionCqe {
            generation_token,
            operation_kind,
            terminal_result: result,
        });
        self.completed_requests = self.completed_requests.saturating_add(1);
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind,
            lifecycle_state: "completion_submitted",
            terminal_result: Some(result),
            source: "daemon_commit_and_fetch_submit",
        });
    }

    pub fn record_completion_submit_failed(&mut self, qid: u16, tag: u16, result: i32) {
        if !self.is_enabled() {
            return;
        }
        let Some(slot) = self.slots.get(&(qid, tag)) else {
            return;
        };
        let generation_token = slot
            .in_flight_generation_token
            .unwrap_or(slot.current_generation_token);
        let operation_kind = slot
            .in_flight_operation_kind
            .unwrap_or(UblkCompletionOperationKind::Unknown(0));
        self.push_event(UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind,
            lifecycle_state: "completion_submit_failed",
            terminal_result: Some(result),
            source: "daemon_commit_and_fetch_submit",
        });
    }

    pub fn record_releases(&mut self) {
        if !self.is_enabled() {
            return;
        }
        let slot_keys = self.slots.keys().copied().collect::<Vec<_>>();
        for (qid, tag) in slot_keys {
            let mut request_release = None;
            let queue_generation_token;
            {
                let Some(slot) = self.slots.get_mut(&(qid, tag)) else {
                    continue;
                };
                if slot.released {
                    continue;
                }
                slot.released = true;
                if let Some(generation_token) = slot.in_flight_generation_token.take() {
                    let operation_kind = slot
                        .in_flight_operation_kind
                        .take()
                        .unwrap_or(UblkCompletionOperationKind::Release);
                    request_release = Some((generation_token, operation_kind));
                }
                queue_generation_token = slot.current_generation_token;
            }
            if let Some((generation_token, operation_kind)) = request_release {
                self.push_event(UblkCompletionTraceEventInput {
                    qid,
                    tag,
                    generation_token,
                    operation_kind,
                    lifecycle_state: "request_released",
                    terminal_result: Some(-libc::ECANCELED),
                    source: "data_queue_release",
                });
            }
            self.push_event(UblkCompletionTraceEventInput {
                qid,
                tag,
                generation_token: queue_generation_token,
                operation_kind: UblkCompletionOperationKind::Release,
                lifecycle_state: "queue_released",
                terminal_result: None,
                source: "data_queue_release",
            });
        }
    }

    pub fn write_if_enabled(&self) -> io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.to_json())
    }

    fn push_event(&mut self, input: UblkCompletionTraceEventInput) {
        let UblkCompletionTraceEventInput {
            qid,
            tag,
            generation_token,
            operation_kind,
            lifecycle_state,
            terminal_result,
            source,
        } = input;
        self.events.push(UblkCompletionTraceEvent {
            sequence: self.next_sequence,
            qid,
            tag,
            generation_token,
            operation_kind,
            lifecycle_state,
            terminal_result,
            source,
        });
        self.next_sequence = self.next_sequence.saturating_add(1);
    }

    fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\n");
        out.push_str("  \"report_version\": 1,\n");
        out.push_str("  \"generated_by\": \"tidefs-block-volume-adapter-daemon\",\n");
        out.push_str("  \"claim_ids\": [\n");
        let _ = writeln!(out, "    \"{UBLK_COMPLETION_ARTIFACT_CLAIM_ID}\"");
        out.push_str("  ],\n");
        let _ = writeln!(
            out,
            "  \"evidence_class\": \"{UBLK_COMPLETION_ARTIFACT_EVIDENCE_CLASS}\","
        );
        out.push_str("  \"evidence_scope\": \"bounded runtime uBLK daemon qid/tag completion lifecycle trace\",\n");
        let _ = writeln!(out, "  \"scenario\": \"{}\",", self.scenario);
        out.push_str("  \"non_claims\": [\n");
        for (index, non_claim) in UBLK_COMPLETION_ARTIFACT_NON_CLAIMS.iter().enumerate() {
            let comma = if index + 1 == UBLK_COMPLETION_ARTIFACT_NON_CLAIMS.len() {
                ""
            } else {
                ","
            };
            let _ = writeln!(out, "    \"{non_claim}\"{comma}");
        }
        out.push_str("  ],\n");
        let _ = writeln!(out, "  \"nr_hw_queues\": {},", self.nr_hw_queues);
        let _ = writeln!(out, "  \"queue_depth\": {},", self.queue_depth);
        let _ = writeln!(
            out,
            "  \"max_completed_requests\": {},",
            self.max_completed_requests
        );
        out.push_str("  \"events\": [\n");
        for (index, event) in self.events.iter().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"sequence\": {},", event.sequence);
            let _ = writeln!(out, "      \"qid\": {},", event.qid);
            let _ = writeln!(out, "      \"tag\": {},", event.tag);
            let _ = writeln!(
                out,
                "      \"generation_token\": {},",
                event.generation_token
            );
            let _ = writeln!(
                out,
                "      \"operation_kind\": \"{}\",",
                event.operation_kind.as_str()
            );
            let _ = writeln!(
                out,
                "      \"lifecycle_state\": \"{}\",",
                event.lifecycle_state
            );
            match event.terminal_result {
                Some(result) => {
                    let _ = writeln!(out, "      \"terminal_result\": {result},");
                }
                None => out.push_str("      \"terminal_result\": null,\n"),
            }
            let _ = writeln!(out, "      \"source\": \"{}\"", event.source);
            out.push_str("    }");
            if index + 1 != self.events.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

fn is_valid_scenario(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
