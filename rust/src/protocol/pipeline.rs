//! Request pipelining and colour-depth switching, as pure state.
//!
//! No I/O and no clocks: every time comes in as an `Instant` argument, and
//! every decision goes out as a list of [`Action`]s for the caller to perform.

use std::time::{Duration, Instant};

/// Update requests kept in flight once a frame exists.
pub const PIPELINE_DEPTH: u32 = 2;
/// How long to wait for the first framebuffer update.
pub const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(15);
/// Silence that ends a depth-switch drain.
pub const SWITCH_QUIET: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Send a FramebufferUpdateRequest for the whole screen.
    Request { incremental: bool },
    /// Send SetPixelFormat for this many bits per pixel.
    SetFormat(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    Update,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineError {
    FirstFrameTimeout,
}

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipelineError::FirstFrameTimeout => write!(
                f,
                "no framebuffer update within 15s — the server may not support the requested colour depth"
            ),
        }
    }
}

impl std::error::Error for PipelineError {}

#[derive(Debug)]
pub struct Pipeline {
    depth: u32,
    outstanding: u32,
    have_frame: bool,
    seen_first: bool,
    first_deadline: Option<Instant>,
    pending_switch: Option<u8>,
    draining: Option<(u8, Instant)>,
    refresh_deferred: bool,
}

impl Pipeline {
    pub fn new(depth: u32, now: Instant) -> Pipeline {
        Pipeline {
            depth,
            outstanding: 0,
            have_frame: false,
            seen_first: false,
            first_deadline: Some(now + FIRST_FRAME_TIMEOUT),
            pending_switch: None,
            draining: None,
            refresh_deferred: false,
        }
    }

    /// The opening request stands alone: until a frame exists every request
    /// is non-incremental, so pipelining would fetch extra whole screens.
    pub fn start(&mut self) -> Vec<Action> {
        self.outstanding += 1;
        vec![Action::Request { incremental: false }]
    }

    pub fn on_message(&mut self, kind: MessageKind, has_data: bool, now: Instant) -> Vec<Action> {
        if let Some((bits, _)) = self.draining {
            self.draining = Some((bits, now + SWITCH_QUIET));
            if kind == MessageKind::Update {
                self.outstanding = self.outstanding.saturating_sub(1);
                self.have_frame = has_data;
            }
            return if self.outstanding == 0 { self.finish_drain() } else { Vec::new() };
        }
        if kind != MessageKind::Update {
            return Vec::new();
        }
        self.seen_first = true;
        self.first_deadline = None;
        self.outstanding = self.outstanding.saturating_sub(1);
        self.have_frame = has_data;
        if let Some(bits) = self.pending_switch.take() {
            self.draining = Some((bits, now + SWITCH_QUIET));
            return if self.outstanding == 0 { self.finish_drain() } else { Vec::new() };
        }
        let target = if self.have_frame { self.depth } else { 1 };
        let mut out = Vec::new();
        while self.outstanding < target {
            self.outstanding += 1;
            out.push(Action::Request { incremental: self.have_frame });
        }
        if self.refresh_deferred {
            self.refresh_deferred = false;
            out.extend(self.refresh_now());
        }
        out
    }

    pub fn request_switch(&mut self, bits: u8) {
        match &mut self.draining {
            Some((target, _)) => *target = bits,
            None => self.pending_switch = Some(bits),
        }
    }

    pub fn request_refresh(&mut self) -> Vec<Action> {
        if self.draining.is_some() || !self.seen_first {
            self.refresh_deferred = true;
            return Vec::new();
        }
        self.refresh_now()
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self.draining {
            Some((_, d)) => Some(d),
            None => self.first_deadline,
        }
    }

    pub fn on_deadline(&mut self, now: Instant) -> Result<Vec<Action>, PipelineError> {
        match self.deadline() {
            Some(d) if now >= d => {}
            _ => return Ok(Vec::new()),
        }
        if self.draining.is_some() {
            Ok(self.finish_drain())
        } else {
            Err(PipelineError::FirstFrameTimeout)
        }
    }

    fn refresh_now(&mut self) -> Vec<Action> {
        self.outstanding = (self.outstanding + 1).min(self.depth);
        vec![Action::Request { incremental: false }]
    }

    fn finish_drain(&mut self) -> Vec<Action> {
        let (bits, _) = self.draining.take().expect("draining");
        // Anything still counted was merged away or will be answered in the
        // new format; keeping it counted would block the full-frame request.
        self.have_frame = false;
        self.outstanding = 1;
        let mut out = vec![Action::SetFormat(bits), Action::Request { incremental: false }];
        if self.refresh_deferred {
            self.refresh_deferred = false;
            out.extend(self.refresh_now());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;
    use MessageKind::*;

    const REQ_F: Action = Request { incremental: false };
    const REQ_T: Action = Request { incremental: true };

    fn steady(t0: Instant) -> Pipeline {
        let mut p = Pipeline::new(2, t0);
        p.start();
        assert_eq!(p.on_message(Update, true, t0), vec![REQ_T, REQ_T]);
        p
    }

    #[test]
    fn first_request_stands_alone() {
        let t0 = Instant::now();
        let mut p = Pipeline::new(2, t0);
        assert_eq!(p.start(), vec![REQ_F]);
    }

    #[test]
    fn after_first_frame_keeps_two_in_flight() {
        let t0 = Instant::now();
        let mut p = Pipeline::new(2, t0);
        p.start();
        assert_eq!(p.on_message(Update, true, t0), vec![REQ_T, REQ_T]);
    }

    #[test]
    fn each_update_replenishes_one() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        assert_eq!(p.on_message(Update, true, t0), vec![REQ_T]);
    }

    #[test]
    fn bell_and_cut_text_do_not_replenish() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        assert_eq!(p.on_message(Other, false, t0), vec![]);
        // before the first frame too, and the first-frame deadline survives
        let mut q = Pipeline::new(2, t0);
        q.start();
        assert_eq!(q.on_message(Other, false, t0), vec![]);
        assert_eq!(q.deadline(), Some(t0 + FIRST_FRAME_TIMEOUT));
    }

    #[test]
    fn first_frame_timeout_after_15s() {
        let t0 = Instant::now();
        let mut p = Pipeline::new(2, t0);
        p.start();
        assert_eq!(p.deadline(), Some(t0 + Duration::from_secs(15)));
        assert_eq!(p.on_deadline(t0 + Duration::from_secs(14)), Ok(vec![]));
        assert_eq!(p.on_deadline(t0 + Duration::from_secs(15)), Err(PipelineError::FirstFrameTimeout));
        assert_eq!(
            PipelineError::FirstFrameTimeout.to_string(),
            "no framebuffer update within 15s — the server may not support the requested colour depth"
        );
    }

    #[test]
    fn first_update_clears_deadline() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        assert_eq!(p.deadline(), None);
        assert_eq!(p.on_deadline(t0 + Duration::from_secs(60)), Ok(vec![]));
    }

    #[test]
    fn first_update_without_data_requests_one_non_incremental() {
        let t0 = Instant::now();
        let mut p = Pipeline::new(2, t0);
        p.start();
        assert_eq!(p.on_message(Update, false, t0), vec![REQ_F]);
    }

    #[test]
    fn switch_waits_for_silence_when_server_merges_requests() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(16);
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(p.on_message(Update, true, t1), vec![]);
        assert_eq!(p.deadline(), Some(t1 + SWITCH_QUIET));
        assert_eq!(p.on_deadline(t1 + SWITCH_QUIET), Ok(vec![SetFormat(16), REQ_F]));
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn deadline_before_expiry_changes_nothing() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(16);
        p.on_message(Update, true, t0);
        assert_eq!(p.on_deadline(t0 + Duration::from_millis(499)), Ok(vec![]));
        assert_eq!(p.deadline(), Some(t0 + SWITCH_QUIET));
    }

    #[test]
    fn switch_finishes_early_when_all_arrive() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(16);
        assert_eq!(p.on_message(Update, true, t0), vec![]);
        assert_eq!(p.on_message(Update, true, t0), vec![SetFormat(16), REQ_F]);
    }

    #[test]
    fn any_message_resets_drain_deadline() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(8);
        p.on_message(Update, true, t0);
        let t1 = t0 + Duration::from_millis(400);
        assert_eq!(p.on_message(Other, false, t1), vec![]);
        assert_eq!(p.deadline(), Some(t1 + SWITCH_QUIET));
    }

    #[test]
    fn latest_switch_wins() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(8);
        p.request_switch(32);
        p.on_message(Update, true, t0);
        p.request_switch(16);
        assert_eq!(p.on_deadline(t0 + SWITCH_QUIET), Ok(vec![SetFormat(16), REQ_F]));
    }

    #[test]
    fn after_switch_only_one_request_until_frame() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(16);
        p.on_message(Update, true, t0);
        p.on_deadline(t0 + SWITCH_QUIET).unwrap();
        assert_eq!(p.on_message(Update, false, t0), vec![REQ_F]);
    }

    #[test]
    fn refresh_never_counts_past_depth() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        assert_eq!(p.request_refresh(), vec![REQ_F]);
        assert_eq!(p.on_message(Update, true, t0), vec![REQ_T]);
    }

    #[test]
    fn refresh_during_drain_is_deferred() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        p.request_switch(16);
        p.on_message(Update, true, t0);
        assert_eq!(p.request_refresh(), vec![]);
        assert_eq!(p.request_refresh(), vec![]);
        assert_eq!(p.on_deadline(t0 + SWITCH_QUIET), Ok(vec![SetFormat(16), REQ_F, REQ_F]));
    }

    #[test]
    fn refresh_before_first_frame_is_deferred_and_collapsed() {
        let t0 = Instant::now();
        let mut p = Pipeline::new(2, t0);
        p.start();
        assert_eq!(p.request_refresh(), vec![]);
        assert_eq!(p.request_refresh(), vec![]);
        assert_eq!(p.on_message(Update, true, t0), vec![REQ_T, REQ_T, REQ_F]);
    }

    #[test]
    fn deadline_with_none_pending_is_safe() {
        let t0 = Instant::now();
        let mut p = steady(t0);
        assert_eq!(p.on_deadline(t0), Ok(vec![]));
    }
}
