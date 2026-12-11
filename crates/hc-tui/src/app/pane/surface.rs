//! Pane host facts, inventory recovery and surface access.
use super::*;

impl Pane {
    /// The probed host facts seed fresh VTs. Late color replies also
    /// update the live VT and its host baseline; libghostty preserves
    /// the program's OSC overrides until the program resets them.
    pub fn set_host_facts(&mut self, host: HostFacts) {
        self.host = host;
        if let State::Live(live) = &mut self.state
            && live.spec.role != Role::Observe
            && let Some(display) = self.host.display()
            && live.sent_facts.as_ref() != Some(&display)
        {
            live.desired_facts = Some(display);
        }
        self.push_controls();
        let (Some(vt), Some(initial)) = (&mut self.vt, &mut self.initial) else {
            return;
        };
        if let Some((width, height)) = self.host.cell_px {
            vt.set_cell_px(width, height);
        }
        // Start from the host baseline, never from the program's live
        // palette: promoting an OSC override would corrupt reset targets.
        let mut baseline = initial.clone();
        if let Some(fg) = self.host.theme.foreground {
            baseline.foreground = fg;
        }
        if let Some(bg) = self.host.theme.background {
            baseline.background = bg;
        }
        for (index, color) in self.host.theme.palette.iter().enumerate() {
            if let Some(color) = color {
                baseline.palette[index] = *color;
            }
        }
        if let Err(error) = vt.set_default_colors(
            self.host.theme.foreground,
            self.host.theme.background,
            Some(&baseline.palette),
        ) {
            if let State::Live(live) = &mut self.state {
                live.vt_broken = Some(format!("host colors: {error}"));
            }
            return;
        }
        *initial = baseline;
    }

    /// The inputs `cell_style` needs: the seeded initial defaults and
    /// the host theme. `initial` is the VT's post-seed colors captured
    /// at creation; `None` when no VT exists yet or its first frame
    /// failed — matching the reference's `initial_default_*: Option`.
    pub fn paint(&self) -> Paint {
        Paint {
            initial_fg: self.initial.as_ref().map(|c| c.foreground),
            initial_bg: self.initial.as_ref().map(|c| c.background),
            initial_palette: self.initial.as_ref().map(|c| c.palette),
            host_fg: self.host.theme.foreground,
            host_bg: self.host.theme.background,
        }
    }

    /// The terminal+role currently wanted; `None` detaches. A spec
    /// change clears ALL pending input — bytes typed for terminal A
    /// never flush into terminal B, and input queued under one role
    /// never flushes under another: queued items are bound to the
    /// wire they were typed for.
    pub fn want(&mut self, spec: Option<Spec>) {
        self.want_retained(spec, None);
    }

    /// The same, carrying a screen handed over for the attach this call
    /// opens: the retained VT stays on screen and the new attach asks the
    /// core for the screen only, continuing it instead of replaying
    /// history.
    pub(crate) fn want_retained(&mut self, spec: Option<Spec>, retained: Option<Retained>) {
        let current = self.spec().cloned();
        if current == spec && retained.is_none() {
            return;
        }
        self.pending.clear();
        self.pending_bytes = 0;
        // A spec change retires the retained screen only when a *different*
        // terminal follows — re-attaching the same one keeps its last
        // paint until fresh bytes land.
        if spec.as_ref().map(|s| &s.terminal) != current.as_ref().map(|s| &s.terminal) {
            self.vt = None;
            self.vt_current = false;
            self.render_cache = None;
            self.incarnation = None;
            self.inventory_incarnation = None;
            self.close_error = None;
            self.dropped_drain = None;
        } else {
            // The old wire is torn down without a handover here: whatever
            // it was about to print is no longer guaranteed to be in this
            // VT, so the next attach replays history instead of trusting
            // it.
            self.vt_current = false;
        }
        self.retained = retained;
        self.teardown(false);
        match spec {
            Some(spec) => self.spawn(spec, false, 0),
            None => {
                self.retained = None;
                self.warm_expect = None;
                self.state = State::Idle;
            }
        }
    }

    /// The terminal the active spec addresses — the lease drain's
    /// "did the attach target change" check.
    pub(crate) fn target(&self) -> Option<&str> {
        self.spec().map(|s| s.terminal.as_str())
    }

    /// The current wire's generation — the lease-drain route id. Each
    /// spawn/reincarnation bumps it, so a lease bound to one attach can
    /// never release into a replacement wire for the same address.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// The active spec, whatever state it's in.
    pub(crate) fn spec(&self) -> Option<&Spec> {
        match &self.state {
            State::Opening { spec, .. } => Some(spec),
            State::Live(live) => Some(&live.spec),
            State::Down { spec, .. } | State::Gone { spec, .. } => Some(spec),
            State::Idle => None,
        }
    }

    /// Install and enforce the current gate before routing can park an old wire.
    pub(crate) fn set_fence(&mut self, fence: std::sync::Arc<crate::app::workflow_fence::Fence>) {
        self.fence = Some(fence);
        self.apply_fence();
    }

    /// Enforce the publish's verdict on a wire that may already exist.
    ///
    /// `spawn` gates every *new* open, but a wire opened before the
    /// publish (an Active/SizeLease attach in flight or already live) would
    /// otherwise keep ownership of a terminal that just became managed.
    /// Both are cancelled here: a proven managed address is downgraded to
    /// a fresh observe-only attach, and an unproven one is parked `Gone`.
    /// The ownership wire's queued and parked input dies with it — keys
    /// typed for that wire must never reach the observe attach or a
    /// replacement program.
    fn apply_fence(&mut self) {
        let Some(fence) = self.fence.clone() else {
            return;
        };
        // The current spec can already name a different terminal. Revoke
        // queued input on every managed drain by its own terminal identity.
        self.parked.retain(|parked| {
            if fence.verdict(&parked.terminal).managed() {
                parked.reader.abort();
                parked.writer.abort();
                false
            } else {
                true
            }
        });
        self.closing
            .retain(|closing| !fence.verdict(&closing.terminal).managed());
        // Owned before any mutation: the verdict below tears the state
        // down, so nothing may borrow `self.spec()` across it.
        let Some(spec) = self.spec().cloned() else {
            return;
        };
        let verdict = fence.verdict(&spec.terminal);
        let owning = match &self.state {
            State::Opening { spec, .. } => Some(spec.role),
            State::Live(live) => Some(live.spec.role),
            _ => None,
        };
        match verdict {
            super::super::workflow_fence::Verdict::Unmanaged => {}
            super::super::workflow_fence::Verdict::ObserveOnly => {
                if owning.is_some_and(|role| role != Role::Observe) {
                    self.drop_ownership_wire();
                    self.spawn(
                        Spec {
                            terminal: spec.terminal,
                            role: Role::Observe,
                        },
                        true,
                        0,
                    );
                }
            }
            super::super::workflow_fence::Verdict::Refuse { reason } => {
                // Even a read-only wire goes: the facts no longer prove
                // this is the recorded terminal, so its screen could be a
                // replacement's.
                self.drop_ownership_wire();
                self.state = State::Gone {
                    spec,
                    reason,
                    permanent: false,
                };
            }
        }
    }

    /// Cancels the current wire and every input item queued for it.
    pub(super) fn drop_ownership_wire(&mut self) {
        self.discard_pending_incarnation();
        self.pending.clear();
        self.pending_bytes = 0;
        self.teardown(false);
        // The screen stays for the read-only view, but nothing may be
        // adopted warm from a wire whose ownership was just revoked.
        self.wire_lost();
        self.vt = None;
        self.vt_current = false;
        self.render_cache = None;
        self.initial = None;
        self.state = State::Idle;
    }

    /// The watcher published a view: reconcile the pane's target with
    /// the authoritative inventory. Lost/finished terminals are never
    /// (re)attached — the pane waits, marked, until the terminal is
    /// live again ("wait for restarted"). An offline inventory keeps
    /// the current state; its rows are stale, not proof of loss.
    pub fn on_view(&mut self, view: &View) {
        // A generation bump means the watcher installed a fresh epoch on
        // a new link — the wire whose death parked a Down pane is gone.
        let epoch_changed =
            self.view_generation.is_some() && self.view_generation != Some(view.generation);
        self.view_generation = Some(view.generation);
        let Some(spec) = self.spec().cloned() else {
            return;
        };
        let term = view.inventory.get(&spec.terminal);
        let next = term.map(|term| (term.created_ms, term.pid));
        let changed = self.inventory_incarnation.is_some() && self.inventory_incarnation != next;
        self.inventory_incarnation = next;
        if !view.inventory.is_offline()
            && changed
            && next.is_some()
            && self.incarnation != next
            && matches!(self.state, State::Live(_) | State::Opening { .. })
        {
            self.teardown(false);
            self.vt = None;
            self.vt_current = false;
            self.render_cache = None;
            self.initial = None;
            self.discard_pending_incarnation();
            self.spawn(spec, true, 0);
            return;
        }
        // The inventory's grid is the authoritative size record when
        // the attach path negotiated no ordered RESIZE: active and
        // legacy-observer viewers track core size events here. A
        // negotiated path ignores it — stream ordering rules there.
        if let State::Live(live) = &mut self.state
            && !live.negotiated
            && let Some(term) = term
        {
            let grid = (term.cols.max(1), term.rows.max(1));
            if grid != live.core_grid {
                live.core_grid = grid;
                self.vt_grid = grid;
                if let Some(vt) = &mut self.vt
                    && !live.paint_gate.await_paint()
                    && let Err(e) = vt.resize(grid.0, grid.1)
                {
                    live.vt_broken = Some(format!("resize: {e}"));
                }
            }
        }
        let gone_reason: Option<String> = match term {
            Some(term) => match classify(term) {
                // Live or starting: attachable, no reason to park.
                Life::Live | Life::Pending => None,
                Life::Finished => Some(match &term.reason {
                    Some(r) => format!("finished·{}", crate::sidebar::clean(r)),
                    None => "finished".into(),
                }),
                Life::Lost => Some(match &term.reason {
                    Some(r) => format!("lost·{}", crate::sidebar::clean(r)),
                    None => "lost — waiting for restart".into(),
                }),
                Life::Other(word) => Some(match &term.reason {
                    Some(r) => format!(
                        "{}·{}",
                        crate::sidebar::clean(&word),
                        crate::sidebar::clean(r)
                    ),
                    None => crate::sidebar::clean(&word),
                }),
            },
            None => Some("not in the inventory".into()),
        };
        match (&self.state, gone_reason) {
            // The terminal died out from under us: park it Gone —
            // including "not in the inventory" (a remote machine's
            // terminals vanish when its line drops). Input queued for
            // the DEAD program incarnation dies with it — a restarted
            // shell must never receive the old program's keystrokes.
            (State::Live(_) | State::Opening { .. }, Some(reason)) => {
                self.teardown(false);
                self.discard_pending_incarnation();
                self.state = State::Gone {
                    spec,
                    reason,
                    permanent: false,
                };
            }
            // Live or starting again after lost/removed: reattach —
            // `resumed`, since nothing about the user's ownership
            // changed; automatic recovery must not stamp fresh
            // size-ownership activity. A Down retry keeps its own
            // timer; its reattach is `resumed` too.
            (State::Gone { permanent, .. }, None) => {
                // Only a recoverable loss reattaches on inventory news —
                // an unsupported core stays parked no matter how often
                // the same-generation view republishes a live row.
                if !permanent {
                    self.spawn(spec, true, 0);
                }
            }
            // A Down retry pending becomes Gone so the banner reflects
            // the authoritative reason.
            (State::Down { .. }, Some(reason)) => {
                self.discard_pending_incarnation();
                self.state = State::Gone {
                    spec,
                    reason,
                    permanent: false,
                };
            }
            // A fresh epoch replaced the link this pane's backoff was
            // waiting on: retry at once — the new wire may attach where
            // the dead one could not — `resumed`, like a fired retry,
            // keeping the backoff count the Down state accumulated. A
            // pane that is up is not touched by a generation bump.
            (State::Down { attempts, .. }, None) if epoch_changed => {
                let attempts = *attempts;
                self.spawn(spec, true, attempts);
            }
            _ => {}
        }
    }

    /// The next instant the pane needs the loop awake: a Down retry,
    /// a live wire's armed paint fallback deadline, or a held
    /// synchronized frame's bounded release.
    pub fn next_wake(&self) -> Option<Instant> {
        match &self.state {
            State::Down { retry_at, .. } => Some(*retry_at),
            State::Live(live) => [
                live.paint_gate.wake(),
                live.repaint.as_ref().map(repaint::Repaint::deadline),
                self.sync_output.wake(),
            ]
            .into_iter()
            .flatten()
            .min(),
            _ => None,
        }
    }

    /// Fires a due retry: a fresh attach for the same spec — `resumed`,
    /// since nothing about the user's ownership changed. On a live
    /// wire, due paint fallback deadlines release instead. `true` when
    /// a `Down` pane moved to `Opening` or a paint fallback released.
    pub fn fire_retry(&mut self, now: Instant) -> bool {
        if let State::Down {
            spec,
            retry_at,
            attempts,
            ..
        } = &self.state
            && *retry_at <= now
        {
            let (spec, attempts) = (spec.clone(), *attempts);
            self.spawn(spec, true, attempts);
            return true;
        }
        let released = self.fire_paint_fallback(now);
        released | self.fire_sync_output(now)
    }

    /// The retained screen, if any — the draw layer clips/pads it.
    pub(crate) fn accepts_route(&self, route: u64) -> bool {
        route == self.generation && matches!(self.state, State::Live(_) | State::Opening { .. })
    }

    pub(crate) fn has_fresh_paint(&self) -> bool {
        matches!(&self.state, State::Live(live) if !live.paint_gate.await_paint() && live.repaint.is_none())
            && self.vt.is_some()
    }

    /// Why a paint wait released without `?9001`, when it did.
    pub fn paint_fallback(&self) -> Option<&str> {
        match &self.state {
            State::Live(live) => live.paint_fallback,
            _ => None,
        }
    }

    pub fn vt(&mut self) -> Option<&mut Vt> {
        self.vt.as_mut()
    }

    /// The live VT and the surface cache it paints through, mutably
    /// paired so the draw layer updates both inside one borrow. A
    /// cache without a VT can never be valid — it clears with it.
    pub(crate) fn vt_and_cache(
        &mut self,
    ) -> (
        Paint,
        Option<(&mut Vt, &mut Option<render_cache::PaneRenderCache>)>,
    ) {
        if self.vt.is_none() {
            self.render_cache = None;
            return (self.paint(), None);
        }
        (
            self.paint(),
            Some((
                self.vt.as_mut().expect("checked above"),
                &mut self.render_cache,
            )),
        )
    }

    #[cfg(test)]
    pub(crate) fn install_vt(&mut self, vt: Vt) {
        self.render_cache = None;
        self.vt = Some(vt);
    }

    pub(crate) fn vt_ref(&self) -> Option<&Vt> {
        self.vt.as_ref()
    }

    /// Pending human input items + dropped count, for the status line.
    pub fn input_backlog(&self) -> (usize, u64) {
        (
            self.pending
                .iter()
                .filter(|item| !matches!(item, Pending::Control(_)))
                .count(),
            self.dropped_input,
        )
    }

    /// One-line state for the status row.
    pub fn status_label(&self, now: Instant) -> String {
        match &self.state {
            State::Idle => "no terminal".into(),
            State::Opening { spec, .. } => format!("attaching {}…", spec.terminal),
            State::Live(live) => {
                let mut s = if live.spec.role == Role::Observe {
                    format!("observing {}", live.spec.terminal)
                } else {
                    live.spec.terminal.clone()
                };
                if self.has_size_mismatch() {
                    s.push_str(" · size may be owned by another viewer — click the size notice to take control");
                }
                if let Some(why) = self.paint_fallback() {
                    s.push_str(&format!(" · {why}"));
                }
                if let Some(why) = &live.vt_broken {
                    s.push_str(&format!(" · {why}"));
                }
                s
            }
            State::Down {
                spec,
                reason,
                retry_at,
                ..
            } => {
                let secs = retry_at.saturating_duration_since(now).as_secs();
                format!("{} · {reason} — retry in {secs}s", spec.terminal)
            }
            State::Gone { spec, reason, .. } => format!("{} · {reason}", spec.terminal),
        }
    }
}
