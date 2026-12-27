//! What a stream's turn keeps while it runs, in one place, and what a new
//! turn on the same stream clears (Go `handleRunIntent`).

use std::time::Instant;

use crate::bridge::Bridge;
use crate::control::Control;
use crate::pass::Pass;
use crate::pending::Bridges;
use crate::recovery::Recovery;
use crate::tool::DoomLoopCounter;
use crate::watchdog::Watchdog;

/// The state of a turn that is run by its stream's actor.
#[derive(Debug)]
pub struct Runtime<E, I> {
    /// What the provider's pass has collected.
    pub pass: Pass,
    /// How often each recovery was tried.
    pub recovery: Recovery,
    /// The execs and questions waiting for the client.
    pub bridges: Bridges<E, I>,
    /// What the watchdogs have seen.
    pub watchdog: Watchdog,
    /// What the turn is to do next.
    pub control: Control,
    /// Numbers the instructions sent to the client.
    pub exec_bridge: Bridge,
    /// Numbers the questions asked of the client.
    pub interaction_bridge: crate::bridge::interaction::InteractionBridge,
    /// Calls repeated with the same arguments, one after another.
    pub doom_loop: DoomLoopCounter,
    /// A repeat warning to attach to the next tool result.
    pub doom_notice: Option<String>,
    /// Calls whose partial stream the client was shown.
    pub partial_tool_call_ids: std::collections::HashSet<String>,
    /// Shell calls the client said it sent to the background (Go
    /// `BackgroundShellActions`: the memory that records one only once).
    pub background_shell_actions: std::collections::HashSet<String>,
    /// How often each native subagent's watchdog was put off rather than
    /// recovered: the client does not stream heartbeats for one, so the
    /// watchdog cannot tell a slow subagent from a dead one.
    pub subagent_watchdog_deferrals: std::collections::HashMap<String, u32>,
}

impl<E, I> Default for Runtime<E, I> {
    fn default() -> Self {
        Self {
            pass: Pass::default(),
            recovery: Recovery::default(),
            bridges: Bridges::default(),
            watchdog: Watchdog::default(),
            control: Control::default(),
            exec_bridge: Bridge::default(),
            interaction_bridge: crate::bridge::interaction::InteractionBridge::default(),
            doom_loop: DoomLoopCounter::default(),
            doom_notice: None,
            partial_tool_call_ids: std::collections::HashSet::new(),
            background_shell_actions: std::collections::HashSet::new(),
            subagent_watchdog_deferrals: std::collections::HashMap::new(),
        }
    }
}

impl<E, I> Runtime<E, I> {
    /// A new turn begins on the stream: nothing waits, nothing is collected,
    /// no completion is remembered and no provider call is asked for. What
    /// the watchdogs have seen and how often most recoveries were tried run
    /// on, as in Go.
    pub fn begin_turn(&mut self, now: Instant) {
        self.pass.begin_turn(now);
        self.recovery.begin_turn();
        self.bridges.begin_turn();
        self.control = Control::default();
    }
}
