/// Marker written into `SendInput` `dwExtraInfo` so our `WH_KEYBOARD_LL` hook
/// always recognizes and ignores synthetic keys produced by TunaKey itself.
pub const TUNAKEY_EXTRA_INFO: usize = 0x5455_4E41; // "TUNA"

/// Virtual-key code for Space (`VK_SPACE`).
pub const VK_SPACE_U32: u32 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    PassThrough,
    Swallow,
    TriggerAndSwallow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk_code: u32,
    pub is_key_down: bool,
    pub is_injected: bool,
    pub extra_info: usize,
    pub timestamp_ms: u64,
    pub modifiers_held: bool,
}

/// Pure, deterministic state machine for detecting 3 consecutive physical
/// `VK_SPACE` presses within `window_ms` while remaining safe with IMEs
/// (Unikey/EVKey), key auto-repeat, modifiers, and synthetic input.
#[derive(Debug, Clone)]
pub struct TripleSpaceStateMachine {
    window_ms: u64,
    enabled: bool,
    timestamps: [u64; 3],
    count: usize,
    space_is_down: bool,
    swallow_next_space_up: bool,
}

impl TripleSpaceStateMachine {
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms: window_ms.max(1),
            enabled: true,
            timestamps: [0; 3],
            count: 0,
            space_is_down: false,
            swallow_next_space_up: false,
        }
    }

    pub fn set_window_ms(&mut self, window_ms: u64) {
        self.window_ms = window_ms.max(1);
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.reset_sequence();
        }
    }

    pub fn reset_sequence(&mut self) {
        self.count = 0;
    }

    pub fn process_event(&mut self, ev: KeyEvent) -> HookDecision {
        // Ignore all injected events (Unikey/EVKey backspaces/packets and our own SendInput).
        if ev.is_injected || ev.extra_info == TUNAKEY_EXTRA_INFO {
            return HookDecision::PassThrough;
        }

        if ev.vk_code != VK_SPACE_U32 {
            if ev.is_key_down {
                self.reset_sequence();
            }
            return HookDecision::PassThrough;
        }

        // Physical VK_SPACE event.
        if !ev.is_key_down {
            self.space_is_down = false;
            if self.swallow_next_space_up {
                self.swallow_next_space_up = false;
                return HookDecision::Swallow;
            }
            return HookDecision::PassThrough;
        }

        // Ignore OS key auto-repeat while Space is physically held down.
        if self.space_is_down {
            return HookDecision::PassThrough;
        }
        self.space_is_down = true;
        // Defensive clear if an earlier key-up was missed by OS hook delivery.
        self.swallow_next_space_up = false;

        if !self.enabled || ev.modifiers_held {
            self.reset_sequence();
            return HookDecision::PassThrough;
        }

        match self.count {
            0 => {
                self.timestamps[0] = ev.timestamp_ms;
                self.count = 1;
                HookDecision::PassThrough
            }
            1 => {
                let t0 = self.timestamps[0];
                if ev.timestamp_ms.saturating_sub(t0) <= self.window_ms {
                    self.timestamps[1] = ev.timestamp_ms;
                    self.count = 2;
                } else {
                    self.timestamps[0] = ev.timestamp_ms;
                    self.count = 1;
                }
                HookDecision::PassThrough
            }
            _ => {
                let t0 = self.timestamps[0];
                let t1 = self.timestamps[1];
                if ev.timestamp_ms.saturating_sub(t0) <= self.window_ms {
                    self.reset_sequence();
                    self.swallow_next_space_up = true;
                    HookDecision::TriggerAndSwallow
                } else if ev.timestamp_ms.saturating_sub(t1) <= self.window_ms {
                    // Slide window so [t1, now] becomes the active 2-press prefix.
                    self.timestamps[0] = t1;
                    self.timestamps[1] = ev.timestamp_ms;
                    self.count = 2;
                    HookDecision::PassThrough
                } else {
                    self.timestamps[0] = ev.timestamp_ms;
                    self.count = 1;
                    HookDecision::PassThrough
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space_down(t: u64) -> KeyEvent {
        KeyEvent {
            vk_code: VK_SPACE_U32,
            is_key_down: true,
            is_injected: false,
            extra_info: 0,
            timestamp_ms: t,
            modifiers_held: false,
        }
    }

    fn space_up(t: u64) -> KeyEvent {
        KeyEvent {
            vk_code: VK_SPACE_U32,
            is_key_down: false,
            is_injected: false,
            extra_info: 0,
            timestamp_ms: t,
            modifiers_held: false,
        }
    }

    fn key_down(vk: u32, t: u64) -> KeyEvent {
        KeyEvent {
            vk_code: vk,
            is_key_down: true,
            is_injected: false,
            extra_info: 0,
            timestamp_ms: t,
            modifiers_held: false,
        }
    }

    #[test]
    fn triggers_on_three_spaces_within_400ms_and_swallows_matching_keyup() {
        let mut sm = TripleSpaceStateMachine::new(400);

        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(120)), HookDecision::PassThrough);

        assert_eq!(sm.process_event(space_down(250)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(270)), HookDecision::PassThrough);

        assert_eq!(
            sm.process_event(space_down(500)),
            HookDecision::TriggerAndSwallow
        );
        // Matching 3rd Space keyup MUST be swallowed.
        assert_eq!(sm.process_event(space_up(520)), HookDecision::Swallow);
        // Subsequent keyup is NOT swallowed.
        assert_eq!(sm.process_event(space_down(600)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(620)), HookDecision::PassThrough);
    }

    #[test]
    fn triggers_at_exact_boundary_400ms() {
        let mut sm = TripleSpaceStateMachine::new(400);
        assert_eq!(sm.process_event(space_down(1000)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(1020)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(1200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(1220)), HookDecision::PassThrough);
        assert_eq!(
            sm.process_event(space_down(1400)),
            HookDecision::TriggerAndSwallow
        );
        assert_eq!(sm.process_event(space_up(1420)), HookDecision::Swallow);
    }

    #[test]
    fn resets_when_window_exceeds_400ms_and_slides_cleanly() {
        let mut sm = TripleSpaceStateMachine::new(400);

        assert_eq!(sm.process_event(space_down(0)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(20)), HookDecision::PassThrough);

        // >400ms gap between 1st and 2nd resets count to 1.
        assert_eq!(sm.process_event(space_down(401)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(420)), HookDecision::PassThrough);

        // 2nd in new sequence
        assert_eq!(sm.process_event(space_down(650)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(670)), HookDecision::PassThrough);

        // 900 - 401 = 499 > 400 -> does NOT trigger, slides window to [650, 900].
        assert_eq!(sm.process_event(space_down(900)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(920)), HookDecision::PassThrough);

        // 1020 - 650 = 370 <= 400 -> triggers on [650, 900, 1020]!
        assert_eq!(
            sm.process_event(space_down(1020)),
            HookDecision::TriggerAndSwallow
        );
        assert_eq!(sm.process_event(space_up(1040)), HookDecision::Swallow);
    }

    #[test]
    fn resets_on_interleaved_non_space_key_down() {
        let mut sm = TripleSpaceStateMachine::new(400);

        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(110)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(210)), HookDecision::PassThrough);

        // Interleaved 'A' key press resets counter.
        assert_eq!(sm.process_event(key_down(0x41, 250)), HookDecision::PassThrough);

        assert_eq!(sm.process_event(space_down(300)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(310)), HookDecision::PassThrough);
    }

    #[test]
    fn resets_when_modifier_held() {
        let mut sm = TripleSpaceStateMachine::new(400);

        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(110)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(210)), HookDecision::PassThrough);

        let mut mod_space = space_down(300);
        mod_space.modifiers_held = true;
        assert_eq!(sm.process_event(mod_space), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(310)), HookDecision::PassThrough);

        // Counter was reset by modifier-held space, so another space does not trigger.
        assert_eq!(sm.process_event(space_down(350)), HookDecision::PassThrough);
    }

    #[test]
    fn ignores_key_auto_repeat_while_space_held() {
        let mut sm = TripleSpaceStateMachine::new(400);

        // Single physical press followed by OS auto-repeats before release.
        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(150)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(250)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(260)), HookDecision::PassThrough);

        // Still only 1 physical press counted; 2nd tap must NOT trigger.
        assert_eq!(sm.process_event(space_down(300)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(310)), HookDecision::PassThrough);

        // 3rd physical tap triggers.
        assert_eq!(
            sm.process_event(space_down(350)),
            HookDecision::TriggerAndSwallow
        );
        assert_eq!(sm.process_event(space_up(360)), HookDecision::Swallow);
    }

    #[test]
    fn ignores_injected_and_tunakey_events_without_breaking_physical_sequence() {
        let mut sm = TripleSpaceStateMachine::new(400);

        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(110)), HookDecision::PassThrough);

        // Injected backspace from Unikey/EVKey must NOT reset the sequence.
        let injected_bs = KeyEvent {
            vk_code: 0x08,
            is_key_down: true,
            is_injected: true,
            extra_info: 0,
            timestamp_ms: 130,
            modifiers_held: false,
        };
        assert_eq!(sm.process_event(injected_bs), HookDecision::PassThrough);

        // Injected Space (either LLKHF_INJECTED or TUNAKEY_EXTRA_INFO) must NOT count or break space_is_down.
        let injected_space = KeyEvent {
            vk_code: VK_SPACE_U32,
            is_key_down: true,
            is_injected: false,
            extra_info: TUNAKEY_EXTRA_INFO,
            timestamp_ms: 150,
            modifiers_held: false,
        };
        assert_eq!(sm.process_event(injected_space), HookDecision::PassThrough);

        assert_eq!(sm.process_event(space_down(200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(210)), HookDecision::PassThrough);
        assert_eq!(
            sm.process_event(space_down(300)),
            HookDecision::TriggerAndSwallow
        );
        assert_eq!(sm.process_event(space_up(310)), HookDecision::Swallow);
    }

    #[test]
    fn disabled_state_passes_through_and_swallow_still_clears_pending_keyup() {
        let mut sm = TripleSpaceStateMachine::new(400);
        assert_eq!(sm.process_event(space_down(100)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(110)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(200)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(210)), HookDecision::PassThrough);
        assert_eq!(
            sm.process_event(space_down(300)),
            HookDecision::TriggerAndSwallow
        );

        // Even if paused immediately after 3rd keydown, the matching 3rd keyup is swallowed.
        sm.set_enabled(false);
        assert_eq!(sm.process_event(space_up(310)), HookDecision::Swallow);

        // While disabled, 3 spaces do not trigger.
        assert_eq!(sm.process_event(space_down(400)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(410)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(450)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(460)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_down(500)), HookDecision::PassThrough);
        assert_eq!(sm.process_event(space_up(510)), HookDecision::PassThrough);
    }
}
