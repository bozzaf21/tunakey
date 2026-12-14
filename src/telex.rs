//! Vietnamese Telex input method engine with traditional ("kiểu cũ") tone placement.
//! Zero-heap-allocation hot path using fixed stack buffers.

const MAX_WORD_LEN: usize = 24;
const MAX_EDIT_BYTES: usize = MAX_WORD_LEN * 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelexEdit {
    pub backspaces: usize,
    buf: [u8; MAX_EDIT_BYTES],
    len: u8,
}

impl TelexEdit {
    fn from_diff(old: &[char], new: &[char]) -> Self {
        let common = old
            .iter()
            .zip(new.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let backspaces = old.len() - common;
        let mut buf = [0u8; MAX_EDIT_BYTES];
        let mut len = 0usize;
        for &ch in &new[common..] {
            let mut tmp = [0u8; 4];
            let encoded = ch.encode_utf8(&mut tmp);
            let bytes = encoded.as_bytes();
            if len + bytes.len() <= buf.len() {
                buf[len..len + bytes.len()].copy_from_slice(bytes);
                len += bytes.len();
            }
        }
        Self {
            backspaces,
            buf,
            len: len as u8,
        }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    None,
    Acute,     // sắc (s)
    Grave,     // huyền (f)
    HookAbove, // hỏi (r)
    Tilde,     // ngã (x)
    DotBelow,  // nặng (j)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VowelMod {
    None,
    Circumflex, // â, ê, ô
    Breve,      // ă
    Horn,       // ơ, ư
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VowelInfo {
    base: char, // lowercase: 'a', 'e', 'i', 'o', 'u', 'y'
    mod_kind: VowelMod,
    tone: Tone,
    upper: bool,
}

#[derive(Debug, Clone)]
pub struct TelexEngine {
    traditional_tone: bool,
    word: [char; MAX_WORD_LEN],
    len: usize,
    overflow: usize,
    /// Bit `i` is set when `word[i]` (`ư`/`Ư`) originated from a standalone `w`/`W` keystroke.
    standalone_w_mask: u32,
}

impl TelexEngine {
    pub fn new(traditional_tone: bool) -> Self {
        Self {
            traditional_tone,
            word: ['\0'; MAX_WORD_LEN],
            len: 0,
            overflow: 0,
            standalone_w_mask: 0,
        }
    }

    pub fn set_traditional_tone(&mut self, traditional: bool) {
        self.traditional_tone = traditional;
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.overflow = 0;
        self.standalone_w_mask = 0;
    }

    pub fn handle_backspace(&mut self) {
        if self.overflow > 0 {
            self.overflow -= 1;
            return;
        }
        if self.len > 0 {
            self.len -= 1;
            self.standalone_w_mask &= !(1u32 << self.len);
        }
    }

    fn push_word_char(&mut self, ch: char) -> bool {
        if self.len < MAX_WORD_LEN {
            self.word[self.len] = ch;
            self.standalone_w_mask &= !(1u32 << self.len);
            self.len += 1;
            true
        } else {
            false
        }
    }

    fn is_initial_qu(&self, u_idx: usize) -> bool {
        u_idx == 1 && self.len >= 2 && self.word[0].eq_ignore_ascii_case(&'q')
    }

    /// Processes an ASCII letter `'a'..='z'` or `'A'..='Z'`.
    /// Returns `Some(TelexEdit)` if the key transformed the current word (caller should
    /// swallow the raw keystroke and inject the edit), or `None` if the key should pass through.
    pub fn push_char(&mut self, ch: char) -> Option<TelexEdit> {
        if !ch.is_ascii_alphabetic() {
            self.clear();
            return None;
        }

        if self.overflow > 0 || self.len >= MAX_WORD_LEN {
            // Word too long to be a normal Vietnamese syllable; track count for backspace until boundary.
            self.overflow += 1;
            return None;
        }

        let old_len = self.len;
        let old_word = self.word;
        let lower = ch.to_ascii_lowercase();

        let transformed = match lower {
            'a' | 'e' | 'o' => self.try_circumflex(lower, ch),
            'w' => self.try_horn_or_breve(ch),
            'd' => self.try_d_stroke(ch),
            's' | 'f' | 'r' | 'x' | 'j' => self.try_tone_key(lower, ch),
            'z' => self.try_remove_tone(),
            _ => false,
        };

        if transformed {
            return Some(TelexEdit::from_diff(
                &old_word[..old_len],
                &self.word[..self.len],
            ));
        }

        // Plain letter: append, normalize `ưo` + coda -> `ươ`, and re-balance any existing tone.
        self.push_word_char(ch);
        let auto_horn = self.try_auto_horn_uo_with_coda();
        let rebalanced = self.rebalance_existing_tone();
        if auto_horn || rebalanced {
            return Some(TelexEdit::from_diff(
                &old_word[..old_len],
                &self.word[..self.len],
            ));
        }

        None
    }

    fn try_circumflex(&mut self, target_base: char, raw_ch: char) -> bool {
        for i in (0..self.len).rev() {
            if let Some(mut v) = decompose_vowel(self.word[i]) {
                if v.base == target_base {
                    if v.mod_kind == VowelMod::None {
                        v.mod_kind = VowelMod::Circumflex;
                        self.word[i] = compose_vowel(v);
                        self.rebalance_existing_tone();
                        return true;
                    } else if v.mod_kind == VowelMod::Circumflex {
                        // Undo circumflex (e.g. "aaa" -> "aa", "eee" -> "ee", "ooo" -> "oo").
                        v.mod_kind = VowelMod::None;
                        self.word[i] = compose_vowel(v);
                        self.push_word_char(raw_ch);
                        self.rebalance_existing_tone();
                        return true;
                    }
                }
            }
        }
        false
    }

    fn try_horn_or_breve(&mut self, raw_ch: char) -> bool {
        // Once a literal 'w'/'W' is in the word (e.g. after `ww` -> `w` or `uww` -> `uw`),
        // don't re-transform on subsequent 'w' presses (safe for `www`, `browse`, etc.).
        if self.word[..self.len]
            .iter()
            .any(|&c| c == 'w' || c == 'W')
        {
            return false;
        }

        // 1. Compound "uo" -> "ươ" (when 'u' and 'o' are adjacent and 'u' is not part of initial "qu").
        for i in 0..self.len.saturating_sub(1) {
            if self.is_initial_qu(i) {
                continue;
            }
            if let (Some(mut v1), Some(mut v2)) = (
                decompose_vowel(self.word[i]),
                decompose_vowel(self.word[i + 1]),
            ) {
                if v1.base == 'u' && v2.base == 'o' {
                    if v1.mod_kind == VowelMod::None && v2.mod_kind == VowelMod::None {
                        if i > 0
                            && decompose_vowel(self.word[i - 1]).is_some_and(|pv| pv.base == 'u')
                        {
                            continue;
                        }
                        v1.mod_kind = VowelMod::Horn;
                        v2.mod_kind = VowelMod::Horn;
                        self.word[i] = compose_vowel(v1);
                        self.word[i + 1] = compose_vowel(v2);
                        self.rebalance_existing_tone();
                        return true;
                    } else if v1.mod_kind == VowelMod::Horn && v2.mod_kind == VowelMod::Horn {
                        // Undo "ươ" + 'w' -> "uo" + 'w'.
                        v1.mod_kind = VowelMod::None;
                        v2.mod_kind = VowelMod::None;
                        self.word[i] = compose_vowel(v1);
                        self.word[i + 1] = compose_vowel(v2);
                        self.standalone_w_mask &= !(1u32 << i);
                        self.push_word_char(raw_ch);
                        self.rebalance_existing_tone();
                        return true;
                    }
                }
            }
        }

        // 2. Diphthong "ua" -> "ưa" unless 'u' is part of initial "qu" (e.g. "quăn", "quăng").
        for i in 0..self.len.saturating_sub(1) {
            if self.is_initial_qu(i) {
                continue;
            }
            if let (Some(mut v1), Some(v2)) = (
                decompose_vowel(self.word[i]),
                decompose_vowel(self.word[i + 1]),
            ) {
                if v1.base == 'u' && v2.base == 'a' {
                    if v1.mod_kind == VowelMod::None && v2.mod_kind == VowelMod::None {
                        if i > 0
                            && decompose_vowel(self.word[i - 1]).is_some_and(|pv| pv.base == 'u')
                        {
                            continue;
                        }
                        v1.mod_kind = VowelMod::Horn;
                        self.word[i] = compose_vowel(v1);
                        self.rebalance_existing_tone();
                        return true;
                    } else if v1.mod_kind == VowelMod::Horn && v2.mod_kind == VowelMod::None {
                        if (self.standalone_w_mask & (1u32 << i)) != 0 {
                            self.standalone_w_mask &= !(1u32 << i);
                            self.word[i] = if v1.upper { 'W' } else { 'w' };
                        } else {
                            v1.mod_kind = VowelMod::None;
                            self.word[i] = compose_vowel(v1);
                            self.push_word_char(raw_ch);
                        }
                        self.rebalance_existing_tone();
                        return true;
                    }
                }
            }
        }

        // 2b. Diphthong "uu" + 'w' -> "ưu" (e.g. "uuw" -> "ưu", "luuw" -> "lưu", "cuusw" -> "cứu").
        for i in 0..self.len.saturating_sub(1) {
            if self.is_initial_qu(i) {
                continue;
            }
            if let (Some(mut v1), Some(v2)) = (
                decompose_vowel(self.word[i]),
                decompose_vowel(self.word[i + 1]),
            ) {
                if v1.base == 'u' && v2.base == 'u' {
                    if v1.mod_kind == VowelMod::None && v2.mod_kind == VowelMod::None {
                        v1.mod_kind = VowelMod::Horn;
                        self.word[i] = compose_vowel(v1);
                        self.rebalance_existing_tone();
                        return true;
                    } else if v1.mod_kind == VowelMod::Horn && v2.mod_kind == VowelMod::None {
                        if (self.standalone_w_mask & (1u32 << i)) != 0 {
                            self.standalone_w_mask &= !(1u32 << i);
                            self.word[i] = if v1.upper { 'W' } else { 'w' };
                        } else {
                            v1.mod_kind = VowelMod::None;
                            self.word[i] = compose_vowel(v1);
                            self.push_word_char(raw_ch);
                        }
                        self.rebalance_existing_tone();
                        return true;
                    }
                }
            }
        }

        // 3. Single 'a' -> 'ă', 'o' -> 'ơ', 'u' -> 'ư' (scanning from right).
        for i in (0..self.len).rev() {
            if let Some(mut v) = decompose_vowel(self.word[i]) {
                let target_mod = match v.base {
                    'a' => Some(VowelMod::Breve),
                    'o' | 'u' => Some(VowelMod::Horn),
                    _ => None,
                };
                if let Some(m) = target_mod {
                    if v.mod_kind == VowelMod::None {
                        if v.base == 'u' {
                            // Never turn the 'u' in initial "qu..." into 'ư'.
                            if self.is_initial_qu(i) {
                                continue;
                            }
                            // Never produce "uư" or "ưư" when two 'u'-base vowels are adjacent.
                            let prev_is_u = i > 0
                                && decompose_vowel(self.word[i - 1])
                                    .is_some_and(|pv| pv.base == 'u');
                            let next_is_u = i + 1 < self.len
                                && decompose_vowel(self.word[i + 1])
                                    .is_some_and(|nv| nv.base == 'u');
                            if prev_is_u || next_is_u {
                                continue;
                            }
                        }
                        v.mod_kind = m;
                        self.word[i] = compose_vowel(v);
                        self.rebalance_existing_tone();
                        return true;
                    } else if v.mod_kind == m {
                        if v.base == 'u' && (self.standalone_w_mask & (1u32 << i)) != 0 {
                            // Undo standalone `w` -> `ư` back to literal `w`.
                            self.standalone_w_mask &= !(1u32 << i);
                            self.word[i] = if v.upper { 'W' } else { 'w' };
                            if i + 1 < self.len {
                                self.push_word_char(raw_ch);
                            }
                            self.rebalance_existing_tone();
                            return true;
                        }
                        // Undo: "aww" -> "aw", "oww" -> "ow", "uww" -> "uw".
                        v.mod_kind = VowelMod::None;
                        self.word[i] = compose_vowel(v);
                        self.push_word_char(raw_ch);
                        self.rebalance_existing_tone();
                        return true;
                    }
                }
            }
        }

        // 4. Standalone 'w' -> 'ư' when no vowel exists yet (or after initial consonant "gi").
        let has_vowel = self.word[..self.len]
            .iter()
            .any(|&c| decompose_vowel(c).is_some());
        let is_bare_gi = self.len == 2
            && self.word[0].eq_ignore_ascii_case(&'g')
            && self.word[1].eq_ignore_ascii_case(&'i');
        if !has_vowel || is_bare_gi {
            let idx = self.len;
            let ch = if raw_ch.is_ascii_uppercase() {
                'Ư'
            } else {
                'ư'
            };
            if self.push_word_char(ch) {
                self.standalone_w_mask |= 1u32 << idx;
                return true;
            }
        }

        false
    }

    /// Converts `ưo` + coda (`c`, `m`, `n`, `p`, `t`, `i`, `u`, etc.) into `ươ` + coda.
    fn try_auto_horn_uo_with_coda(&mut self) -> bool {
        if self.len < 3 {
            return false;
        }
        let last_ch = self.word[self.len - 1].to_ascii_lowercase();
        let is_coda = !matches!(last_ch, 'a' | 'e' | 'o' | 'y' | 'w');
        if !is_coda {
            return false;
        }
        for i in 0..self.len.saturating_sub(2) {
            if let (Some(v1), Some(mut v2)) = (
                decompose_vowel(self.word[i]),
                decompose_vowel(self.word[i + 1]),
            ) {
                if v1.base == 'u'
                    && v1.mod_kind == VowelMod::Horn
                    && v2.base == 'o'
                    && v2.mod_kind == VowelMod::None
                {
                    v2.mod_kind = VowelMod::Horn;
                    self.word[i + 1] = compose_vowel(v2);
                    return true;
                }
            }
        }
        false
    }

    fn try_d_stroke(&mut self, raw_ch: char) -> bool {
        if self.len == 0 {
            return false;
        }
        match self.word[0] {
            'd' => {
                self.word[0] = 'đ';
                true
            }
            'D' => {
                self.word[0] = 'Đ';
                true
            }
            'đ' => {
                self.word[0] = 'd';
                self.push_word_char(raw_ch);
                true
            }
            'Đ' => {
                self.word[0] = 'D';
                self.push_word_char(raw_ch);
                true
            }
            _ => false,
        }
    }

    fn try_tone_key(&mut self, lower: char, raw_ch: char) -> bool {
        let new_tone = match lower {
            's' => Tone::Acute,
            'f' => Tone::Grave,
            'r' => Tone::HookAbove,
            'x' => Tone::Tilde,
            'j' => Tone::DotBelow,
            _ => return false,
        };

        let Some(target) = self.find_tone_target_index() else {
            return false;
        };

        let current_tone = self.extract_word_tone();
        if current_tone == new_tone {
            // Double tone key undoes tone and appends raw key (e.g. "ass" -> "as").
            self.clear_all_tones();
            self.push_word_char(raw_ch);
            return true;
        }

        self.clear_all_tones();
        if let Some(mut v) = decompose_vowel(self.word[target]) {
            v.tone = new_tone;
            self.word[target] = compose_vowel(v);
            return true;
        }
        false
    }

    fn try_remove_tone(&mut self) -> bool {
        if self.extract_word_tone() != Tone::None {
            self.clear_all_tones();
            return true;
        }
        false
    }

    fn extract_word_tone(&self) -> Tone {
        for &ch in &self.word[..self.len] {
            if let Some(v) = decompose_vowel(ch) {
                if v.tone != Tone::None {
                    return v.tone;
                }
            }
        }
        Tone::None
    }

    fn clear_all_tones(&mut self) {
        for ch in &mut self.word[..self.len] {
            if let Some(mut v) = decompose_vowel(*ch) {
                if v.tone != Tone::None {
                    v.tone = Tone::None;
                    *ch = compose_vowel(v);
                }
            }
        }
    }

    /// If the word already carries a tone mark, ensures it sits on the proper vowel
    /// after adding/modifying letters (e.g. "tóa" + 'n' -> "toán", "nứo" + 'c' -> "nước").
    fn rebalance_existing_tone(&mut self) -> bool {
        let tone = self.extract_word_tone();
        if tone == Tone::None {
            return false;
        }
        let Some(target) = self.find_tone_target_index() else {
            return false;
        };
        let current_pos = self.word[..self.len]
            .iter()
            .position(|&c| decompose_vowel(c).is_some_and(|v| v.tone != Tone::None));
        if current_pos == Some(target) {
            return false;
        }
        self.clear_all_tones();
        if let Some(mut v) = decompose_vowel(self.word[target]) {
            v.tone = tone;
            self.word[target] = compose_vowel(v);
            return true;
        }
        false
    }

    fn find_tone_target_index(&self) -> Option<usize> {
        const DUMMY: VowelInfo = VowelInfo {
            base: 'a',
            mod_kind: VowelMod::None,
            tone: Tone::None,
            upper: false,
        };
        let mut vowels = [(0usize, DUMMY); MAX_WORD_LEN];
        let mut vlen = 0usize;

        for (i, &ch) in self.word[..self.len].iter().enumerate() {
            let Some(v) = decompose_vowel(ch) else {
                continue;
            };
            // Skip 'u' in initial "qu" if another vowel follows.
            if i == 1
                && v.base == 'u'
                && self.word[0].eq_ignore_ascii_case(&'q')
                && i + 1 < self.len
                && decompose_vowel(self.word[i + 1]).is_some()
            {
                continue;
            }
            // Skip 'i' in initial "gi" if another vowel follows.
            if i == 1
                && v.base == 'i'
                && self.word[0].eq_ignore_ascii_case(&'g')
                && i + 1 < self.len
                && decompose_vowel(self.word[i + 1]).is_some()
            {
                continue;
            }
            vowels[vlen] = (i, v);
            vlen += 1;
        }

        if vlen == 0 {
            return None;
        }
        if vlen == 1 {
            return Some(vowels[0].0);
        }

        // Priority 1: modified vowels (â, ă, ê, ô, ơ, ư).
        // For "ươ" (two horn vowels), Vietnamese places tone on 'ơ' (the second one).
        let mut last_modified = None;
        for &(idx, v) in &vowels[..vlen] {
            if v.mod_kind != VowelMod::None {
                last_modified = Some(idx);
            }
        }
        if let Some(idx) = last_modified {
            return Some(idx);
        }

        // Priority 2: 3 vowels (e.g. oai, uyu, oeo) -> middle vowel.
        if vlen >= 3 {
            return Some(vowels[1].0);
        }

        // Priority 3: 2 unmodified vowels.
        let last_vowel_idx = vowels[1].0;
        let has_final_consonant = last_vowel_idx + 1 < self.len
            && self.word[last_vowel_idx + 1..self.len]
                .iter()
                .all(|c| decompose_vowel(*c).is_none());

        if has_final_consonant {
            // Closed syllable (toán, hoàn, tiến, khuyên): always 2nd vowel.
            Some(vowels[1].0)
        } else {
            let (b0, b1) = (vowels[0].1.base, vowels[1].1.base);
            if matches!((b0, b1), ('o', 'a') | ('o', 'e') | ('u', 'y')) {
                // Traditional ("kiểu cũ"): hoà, thuý, khoẻ (2nd vowel).
                // Modern ("kiểu mới"): hòa, thúy, khỏe (1st vowel).
                if self.traditional_tone {
                    Some(vowels[1].0)
                } else {
                    Some(vowels[0].0)
                }
            } else {
                // Other open 2-vowel syllables (cái, của, mùa, giỏi): always 1st vowel.
                Some(vowels[0].0)
            }
        }
    }
}

fn decompose_vowel(ch: char) -> Option<VowelInfo> {
    let upper = ch.is_uppercase();
    let lc = ch.to_lowercase().next()?;
    let (base, mod_kind, tone) = match lc {
        'a' => ('a', VowelMod::None, Tone::None),
        'á' => ('a', VowelMod::None, Tone::Acute),
        'à' => ('a', VowelMod::None, Tone::Grave),
        'ả' => ('a', VowelMod::None, Tone::HookAbove),
        'ã' => ('a', VowelMod::None, Tone::Tilde),
        'ạ' => ('a', VowelMod::None, Tone::DotBelow),

        'ă' => ('a', VowelMod::Breve, Tone::None),
        'ắ' => ('a', VowelMod::Breve, Tone::Acute),
        'ằ' => ('a', VowelMod::Breve, Tone::Grave),
        'ẳ' => ('a', VowelMod::Breve, Tone::HookAbove),
        'ẵ' => ('a', VowelMod::Breve, Tone::Tilde),
        'ặ' => ('a', VowelMod::Breve, Tone::DotBelow),

        'â' => ('a', VowelMod::Circumflex, Tone::None),
        'ấ' => ('a', VowelMod::Circumflex, Tone::Acute),
        'ầ' => ('a', VowelMod::Circumflex, Tone::Grave),
        'ẩ' => ('a', VowelMod::Circumflex, Tone::HookAbove),
        'ẫ' => ('a', VowelMod::Circumflex, Tone::Tilde),
        'ậ' => ('a', VowelMod::Circumflex, Tone::DotBelow),

        'e' => ('e', VowelMod::None, Tone::None),
        'é' => ('e', VowelMod::None, Tone::Acute),
        'è' => ('e', VowelMod::None, Tone::Grave),
        'ẻ' => ('e', VowelMod::None, Tone::HookAbove),
        'ẽ' => ('e', VowelMod::None, Tone::Tilde),
        'ẹ' => ('e', VowelMod::None, Tone::DotBelow),

        'ê' => ('e', VowelMod::Circumflex, Tone::None),
        'ế' => ('e', VowelMod::Circumflex, Tone::Acute),
        'ề' => ('e', VowelMod::Circumflex, Tone::Grave),
        'ể' => ('e', VowelMod::Circumflex, Tone::HookAbove),
        'ễ' => ('e', VowelMod::Circumflex, Tone::Tilde),
        'ệ' => ('e', VowelMod::Circumflex, Tone::DotBelow),

        'i' => ('i', VowelMod::None, Tone::None),
        'í' => ('i', VowelMod::None, Tone::Acute),
        'ì' => ('i', VowelMod::None, Tone::Grave),
        'ỉ' => ('i', VowelMod::None, Tone::HookAbove),
        'ĩ' => ('i', VowelMod::None, Tone::Tilde),
        'ị' => ('i', VowelMod::None, Tone::DotBelow),

        'o' => ('o', VowelMod::None, Tone::None),
        'ó' => ('o', VowelMod::None, Tone::Acute),
        'ò' => ('o', VowelMod::None, Tone::Grave),
        'ỏ' => ('o', VowelMod::None, Tone::HookAbove),
        'õ' => ('o', VowelMod::None, Tone::Tilde),
        'ọ' => ('o', VowelMod::None, Tone::DotBelow),

        'ô' => ('o', VowelMod::Circumflex, Tone::None),
        'ố' => ('o', VowelMod::Circumflex, Tone::Acute),
        'ồ' => ('o', VowelMod::Circumflex, Tone::Grave),
        'ổ' => ('o', VowelMod::Circumflex, Tone::HookAbove),
        'ỗ' => ('o', VowelMod::Circumflex, Tone::Tilde),
        'ộ' => ('o', VowelMod::Circumflex, Tone::DotBelow),

        'ơ' => ('o', VowelMod::Horn, Tone::None),
        'ớ' => ('o', VowelMod::Horn, Tone::Acute),
        'ờ' => ('o', VowelMod::Horn, Tone::Grave),
        'ở' => ('o', VowelMod::Horn, Tone::HookAbove),
        'ỡ' => ('o', VowelMod::Horn, Tone::Tilde),
        'ợ' => ('o', VowelMod::Horn, Tone::DotBelow),

        'u' => ('u', VowelMod::None, Tone::None),
        'ú' => ('u', VowelMod::None, Tone::Acute),
        'ù' => ('u', VowelMod::None, Tone::Grave),
        'ủ' => ('u', VowelMod::None, Tone::HookAbove),
        'ũ' => ('u', VowelMod::None, Tone::Tilde),
        'ụ' => ('u', VowelMod::None, Tone::DotBelow),

        'ư' => ('u', VowelMod::Horn, Tone::None),
        'ứ' => ('u', VowelMod::Horn, Tone::Acute),
        'ừ' => ('u', VowelMod::Horn, Tone::Grave),
        'ử' => ('u', VowelMod::Horn, Tone::HookAbove),
        'ữ' => ('u', VowelMod::Horn, Tone::Tilde),
        'ự' => ('u', VowelMod::Horn, Tone::DotBelow),

        'y' => ('y', VowelMod::None, Tone::None),
        'ý' => ('y', VowelMod::None, Tone::Acute),
        'ỳ' => ('y', VowelMod::None, Tone::Grave),
        'ỷ' => ('y', VowelMod::None, Tone::HookAbove),
        'ỹ' => ('y', VowelMod::None, Tone::Tilde),
        'ỵ' => ('y', VowelMod::None, Tone::DotBelow),

        _ => return None,
    };

    Some(VowelInfo {
        base,
        mod_kind,
        tone,
        upper,
    })
}

fn compose_vowel(v: VowelInfo) -> char {
    let lc = match (v.base, v.mod_kind, v.tone) {
        ('a', VowelMod::None, Tone::None) => 'a',
        ('a', VowelMod::None, Tone::Acute) => 'á',
        ('a', VowelMod::None, Tone::Grave) => 'à',
        ('a', VowelMod::None, Tone::HookAbove) => 'ả',
        ('a', VowelMod::None, Tone::Tilde) => 'ã',
        ('a', VowelMod::None, Tone::DotBelow) => 'ạ',

        ('a', VowelMod::Breve, Tone::None) => 'ă',
        ('a', VowelMod::Breve, Tone::Acute) => 'ắ',
        ('a', VowelMod::Breve, Tone::Grave) => 'ằ',
        ('a', VowelMod::Breve, Tone::HookAbove) => 'ẳ',
        ('a', VowelMod::Breve, Tone::Tilde) => 'ẵ',
        ('a', VowelMod::Breve, Tone::DotBelow) => 'ặ',

        ('a', VowelMod::Circumflex, Tone::None) => 'â',
        ('a', VowelMod::Circumflex, Tone::Acute) => 'ấ',
        ('a', VowelMod::Circumflex, Tone::Grave) => 'ầ',
        ('a', VowelMod::Circumflex, Tone::HookAbove) => 'ẩ',
        ('a', VowelMod::Circumflex, Tone::Tilde) => 'ẫ',
        ('a', VowelMod::Circumflex, Tone::DotBelow) => 'ậ',

        ('e', VowelMod::None, Tone::None) => 'e',
        ('e', VowelMod::None, Tone::Acute) => 'é',
        ('e', VowelMod::None, Tone::Grave) => 'è',
        ('e', VowelMod::None, Tone::HookAbove) => 'ẻ',
        ('e', VowelMod::None, Tone::Tilde) => 'ẽ',
        ('e', VowelMod::None, Tone::DotBelow) => 'ẹ',

        ('e', VowelMod::Circumflex, Tone::None) => 'ê',
        ('e', VowelMod::Circumflex, Tone::Acute) => 'ế',
        ('e', VowelMod::Circumflex, Tone::Grave) => 'ề',
        ('e', VowelMod::Circumflex, Tone::HookAbove) => 'ể',
        ('e', VowelMod::Circumflex, Tone::Tilde) => 'ễ',
        ('e', VowelMod::Circumflex, Tone::DotBelow) => 'ệ',

        ('i', VowelMod::None, Tone::None) => 'i',
        ('i', VowelMod::None, Tone::Acute) => 'í',
        ('i', VowelMod::None, Tone::Grave) => 'ì',
        ('i', VowelMod::None, Tone::HookAbove) => 'ỉ',
        ('i', VowelMod::None, Tone::Tilde) => 'ĩ',
        ('i', VowelMod::None, Tone::DotBelow) => 'ị',

        ('o', VowelMod::None, Tone::None) => 'o',
        ('o', VowelMod::None, Tone::Acute) => 'ó',
        ('o', VowelMod::None, Tone::Grave) => 'ò',
        ('o', VowelMod::None, Tone::HookAbove) => 'ỏ',
        ('o', VowelMod::None, Tone::Tilde) => 'õ',
        ('o', VowelMod::None, Tone::DotBelow) => 'ọ',

        ('o', VowelMod::Circumflex, Tone::None) => 'ô',
        ('o', VowelMod::Circumflex, Tone::Acute) => 'ố',
        ('o', VowelMod::Circumflex, Tone::Grave) => 'ồ',
        ('o', VowelMod::Circumflex, Tone::HookAbove) => 'ổ',
        ('o', VowelMod::Circumflex, Tone::Tilde) => 'ỗ',
        ('o', VowelMod::Circumflex, Tone::DotBelow) => 'ộ',

        ('o', VowelMod::Horn, Tone::None) => 'ơ',
        ('o', VowelMod::Horn, Tone::Acute) => 'ớ',
        ('o', VowelMod::Horn, Tone::Grave) => 'ờ',
        ('o', VowelMod::Horn, Tone::HookAbove) => 'ở',
        ('o', VowelMod::Horn, Tone::Tilde) => 'ỡ',
        ('o', VowelMod::Horn, Tone::DotBelow) => 'ợ',

        ('u', VowelMod::None, Tone::None) => 'u',
        ('u', VowelMod::None, Tone::Acute) => 'ú',
        ('u', VowelMod::None, Tone::Grave) => 'ù',
        ('u', VowelMod::None, Tone::HookAbove) => 'ủ',
        ('u', VowelMod::None, Tone::Tilde) => 'ũ',
        ('u', VowelMod::None, Tone::DotBelow) => 'ụ',

        ('u', VowelMod::Horn, Tone::None) => 'ư',
        ('u', VowelMod::Horn, Tone::Acute) => 'ứ',
        ('u', VowelMod::Horn, Tone::Grave) => 'ừ',
        ('u', VowelMod::Horn, Tone::HookAbove) => 'ử',
        ('u', VowelMod::Horn, Tone::Tilde) => 'ữ',
        ('u', VowelMod::Horn, Tone::DotBelow) => 'ự',

        ('y', VowelMod::None, Tone::None) => 'y',
        ('y', VowelMod::None, Tone::Acute) => 'ý',
        ('y', VowelMod::None, Tone::Grave) => 'ỳ',
        ('y', VowelMod::None, Tone::HookAbove) => 'ỷ',
        ('y', VowelMod::None, Tone::Tilde) => 'ỹ',
        ('y', VowelMod::None, Tone::DotBelow) => 'ỵ',

        _ => v.base,
    };

    if v.upper {
        lc.to_uppercase().next().unwrap_or(lc)
    } else {
        lc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_word(engine: &mut TelexEngine, keys: &str) -> String {
        engine.clear();
        let mut screen = String::new();
        for ch in keys.chars() {
            if let Some(edit) = engine.push_char(ch) {
                for _ in 0..edit.backspaces {
                    screen.pop();
                }
                screen.push_str(edit.as_str());
            } else {
                screen.push(ch);
            }
        }
        screen
    }

    #[test]
    fn basic_vietnamese_words() {
        let mut e = TelexEngine::new(true);
        assert_eq!(type_word(&mut e, "vieetj"), "việt");
        assert_eq!(type_word(&mut e, "vietej"), "việt");
        assert_eq!(type_word(&mut e, "ddi"), "đi");
        assert_eq!(type_word(&mut e, "DDang"), "Đang");
        assert_eq!(type_word(&mut e, "truwowngf"), "trường");
        assert_eq!(type_word(&mut e, "duowcj"), "dược");
        assert_eq!(type_word(&mut e, "dduowcj"), "được");
        assert_eq!(type_word(&mut e, "naang"), "nâng");
        assert_eq!(type_word(&mut e, "trangw"), "trăng");
    }

    #[test]
    fn ua_plus_w_produces_ua_horn_except_qu() {
        let mut e = TelexEngine::new(true);
        assert_eq!(type_word(&mut e, "suawr"), "sửa");
        assert_eq!(type_word(&mut e, "suwar"), "sửa");
        assert_eq!(type_word(&mut e, "suarw"), "sửa");
        assert_eq!(type_word(&mut e, "suaw"), "sưa");
        assert_eq!(type_word(&mut e, "muaw"), "mưa");
        assert_eq!(type_word(&mut e, "cuawr"), "cửa");
        assert_eq!(type_word(&mut e, "cuarw"), "cửa");
        assert_eq!(type_word(&mut e, "chuaw"), "chưa");
        assert_eq!(type_word(&mut e, "luawr"), "lửa");
        assert_eq!(type_word(&mut e, "vuawf"), "vừa");
        assert_eq!(type_word(&mut e, "nguawj"), "ngựa");
        assert_eq!(type_word(&mut e, "SUAWR"), "SỬA");

        // Initial "qu" followed by 'a' keeps 'u' and breves 'a'.
        assert_eq!(type_word(&mut e, "quawn"), "quăn");
        assert_eq!(type_word(&mut e, "quanw"), "quăn");
        assert_eq!(type_word(&mut e, "quangw"), "quăng");
        assert_eq!(type_word(&mut e, "quawng"), "quăng");
        assert_eq!(type_word(&mut e, "quasw"), "quắ");
        assert_eq!(type_word(&mut e, "quowf"), "quờ");
        assert_eq!(type_word(&mut e, "hoacwj"), "hoặc");
    }

    #[test]
    fn fixes_all_three_u_horn_bugs() {
        let mut e = TelexEngine::new(true);

        // 1. uu + w -> ưu (e.g. "tối ưu", "lưu", "cứu"), never "uư".
        assert_eq!(type_word(&mut e, "uuw"), "ưu");
        assert_eq!(type_word(&mut e, "uuww"), "uuw");
        assert_eq!(type_word(&mut e, "luuw"), "lưu");
        assert_eq!(type_word(&mut e, "cuusw"), "cứu");
        assert_eq!(type_word(&mut e, "cuuws"), "cứu");
        assert_eq!(type_word(&mut e, "huuwx"), "hữu");
        assert_eq!(type_word(&mut e, "luwu"), "lưu");
        assert_eq!(type_word(&mut e, "luwuw"), "luuw");
        assert!(!type_word(&mut e, "uuw").contains("uư"));

        // 2. Standalone w -> ư and ww -> w.
        assert_eq!(type_word(&mut e, "uw"), "ư");
        assert_eq!(type_word(&mut e, "uww"), "uw");
        assert_eq!(type_word(&mut e, "w"), "ư");
        assert_eq!(type_word(&mut e, "W"), "Ư");
        assert_eq!(type_word(&mut e, "ww"), "w");
        assert_eq!(type_word(&mut e, "WW"), "W");
        assert_eq!(type_word(&mut e, "www"), "ww");
        assert_eq!(type_word(&mut e, "nhw"), "như");
        assert_eq!(type_word(&mut e, "nhww"), "nhw");
        assert_eq!(type_word(&mut e, "twf"), "từ");
        assert_eq!(type_word(&mut e, "swar"), "sửa");
        assert_eq!(type_word(&mut e, "chwa"), "chưa");
        assert_eq!(type_word(&mut e, "mwa"), "mưa");
        assert_eq!(type_word(&mut e, "giwax"), "giữa");
        assert_eq!(type_word(&mut e, "new"), "new");
        assert_eq!(type_word(&mut e, "view"), "view");

        // 3. ưo + coda -> ươ.
        assert_eq!(type_word(&mut e, "dduwocj"), "được");
        assert_eq!(type_word(&mut e, "truwowngf"), "trường");
        assert_eq!(type_word(&mut e, "truwongf"), "trường");
        assert_eq!(type_word(&mut e, "huowng"), "hương");
        assert_eq!(type_word(&mut e, "huwong"), "hương");
        assert_eq!(type_word(&mut e, "nuowcs"), "nước");
        assert_eq!(type_word(&mut e, "nuwocs"), "nước");
        assert_eq!(type_word(&mut e, "nuwosc"), "nước");
        assert_eq!(type_word(&mut e, "nguwowif"), "người");
        assert_eq!(type_word(&mut e, "nguwoif"), "người");
        assert_eq!(type_word(&mut e, "nguwowi"), "ngươi");
        assert_eq!(type_word(&mut e, "huwou"), "hươu");
    }

    #[test]
    fn traditional_tone_placement_kieu_cu() {
        let mut e = TelexEngine::new(true);
        assert_eq!(type_word(&mut e, "hoaf"), "hoà");
        assert_eq!(type_word(&mut e, "thuys"), "thuý");
        assert_eq!(type_word(&mut e, "khoer"), "khoẻ");
        assert_eq!(type_word(&mut e, "toaf"), "toà");
        assert_eq!(type_word(&mut e, "quaf"), "quà");
        assert_eq!(type_word(&mut e, "giuf"), "giù");
        assert_eq!(type_word(&mut e, "gif"), "gì");
        // Closed syllables still put tone on 2nd vowel.
        assert_eq!(type_word(&mut e, "toans"), "toán");
        assert_eq!(type_word(&mut e, "toasn"), "toán");
        assert_eq!(type_word(&mut e, "hoanf"), "hoàn");
    }

    #[test]
    fn double_key_undo_and_z_clear() {
        let mut e = TelexEngine::new(true);
        assert_eq!(type_word(&mut e, "aaa"), "aa");
        assert_eq!(type_word(&mut e, "ddd"), "dd");
        assert_eq!(type_word(&mut e, "ass"), "as");
        assert_eq!(type_word(&mut e, "toansz"), "toan");
    }

    #[test]
    fn minimal_backspace_diff_is_used() {
        let mut e = TelexEngine::new(true);
        assert_eq!(e.push_char('v'), None);
        assert_eq!(e.push_char('i'), None);
        assert_eq!(e.push_char('e'), None);
        let e1 = e.push_char('e').unwrap();
        assert_eq!(e1.backspaces, 1);
        assert_eq!(e1.as_str(), "ê");

        assert_eq!(e.push_char('t'), None);
        let edit = e.push_char('j').unwrap();
        assert_eq!(edit.backspaces, 2);
        assert_eq!(edit.as_str(), "ệt");
    }

    #[test]
    fn backspace_syncs_word_buffer() {
        let mut e = TelexEngine::new(true);
        assert_eq!(e.push_char('d'), None);
        let edit = e.push_char('d').unwrap();
        assert_eq!(edit.backspaces, 1);
        assert_eq!(edit.as_str(), "đ");
        e.handle_backspace();
        assert_eq!(e.push_char('a'), None);

        // Backspace on standalone 'w' clears standalone mask cleanly.
        e.clear();
        let w_edit = e.push_char('w').unwrap();
        assert_eq!(w_edit.backspaces, 0);
        assert_eq!(w_edit.as_str(), "ư");
        e.handle_backspace();
        let w2 = e.push_char('w').unwrap();
        assert_eq!(w2.as_str(), "ư");
    }
}
