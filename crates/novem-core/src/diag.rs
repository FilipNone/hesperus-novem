// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Bring-up diagnostics.
//!
//! Traces go through here instead of `eprintln!` so the workspace lint
//! against printing to stderr keeps its meaning: everything that reaches
//! stderr is an emulator diagnostic, and it is all opt-in through the
//! `NOVEM_*` environment switches.

use std::fmt::Arguments;
use std::io::Write;

/// Writes one diagnostic line to stderr.
pub fn trace(args: Arguments<'_>) {
    let mut out = std::io::stderr().lock();
    let _ = writeln!(out, "{args}");
}

/// Reads a hexadecimal address from an environment variable, once.
pub fn env_address(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok())
}

/// Whether a diagnostic switch is set.
pub fn enabled(name: &str) -> bool {
    std::env::var_os(name).is_some()
}

/// A supervisor call that has not returned yet.
#[derive(Debug, Clone)]
pub struct PendingCall {
    pub core: u64,
    pub function: u64,
    pub args: [u64; 5],
    pub lr: u64,
    pub return_pc: u64,
    pub sp: u64,
    pub at: u64,
    /// Code addresses found on the caller's stack.
    pub stack: String,
}

type PendingMap = std::collections::HashMap<(u64, u64), PendingCall>;

fn pending_calls() -> &'static std::sync::Mutex<PendingMap> {
    static CALLS: std::sync::OnceLock<std::sync::Mutex<PendingMap>> = std::sync::OnceLock::new();
    CALLS.get_or_init(|| std::sync::Mutex::new(PendingMap::new()))
}

/// Notes a supervisor call, for `NOVEM_TRACE_WAITS`.
pub fn call_entered(call: PendingCall) {
    if let Ok(mut calls) = pending_calls().lock() {
        calls.insert((call.return_pc, call.sp), call);
    }
}

/// Notes a return to `pc` with stack `sp`, which completes a call made
/// from there.
pub fn call_returned(pc: u64, sp: u64) {
    if let Ok(mut calls) = pending_calls().lock() {
        calls.remove(&(pc, sp));
    }
}

/// The calls still waiting, oldest first.
pub fn calls_pending() -> Vec<PendingCall> {
    let mut calls: Vec<PendingCall> = pending_calls()
        .lock()
        .map(|calls| calls.values().cloned().collect())
        .unwrap_or_default();
    calls.sort_by_key(|call| call.at);
    calls
}
