//! Pure-Rust bounded Thompson-NFA regex and segment-glob matchers for declarative Store
//! policies (zero external regex/glob crates, immune to ReDoS, fail-closed on malformed syntax).

use std::collections::BTreeSet;

pub const MAX_REGEX_PATTERN_LEN: usize = 512;
pub const MAX_REGEX_INSTRUCTIONS: usize = 1024;
pub const MAX_REGEX_REPEAT: usize = 128;

pub const MAX_GLOB_LEN: usize = 1024;
pub const MAX_GLOB_SEGMENTS: usize = 64;
const MAX_GLOB_BRACE_BRANCHES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CharMatcher {
    AnyExceptNewline,
    Literal { ch: char, case_insensitive: bool },
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    Class { negated: bool, items: Vec<ClassItem>, case_insensitive: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    Word,
    Space,
}

impl CharMatcher {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::AnyExceptNewline => ch != '\n',
            Self::Literal { ch: target, case_insensitive } => {
                if *case_insensitive {
                    eq_ci(ch, *target)
                } else {
                    ch == *target
                }
            }
            Self::Digit => ch.is_ascii_digit(),
            Self::NonDigit => !ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::NonWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            Self::Space => ch.is_whitespace(),
            Self::NonSpace => !ch.is_whitespace(),
            Self::Class { negated, items, case_insensitive } => {
                let hit = items.iter().any(|it| match it {
                    ClassItem::Single(c) => {
                        if *case_insensitive { eq_ci(ch, *c) } else { ch == *c }
                    }
                    ClassItem::Range(lo, hi) => {
                        if *case_insensitive {
                            let lc = ch.to_ascii_lowercase();
                            let llo = lo.to_ascii_lowercase();
                            let lhi = hi.to_ascii_lowercase();
                            (llo <= lc && lc <= lhi) || (*lo <= ch && ch <= *hi)
                        } else {
                            *lo <= ch && ch <= *hi
                        }
                    }
                    ClassItem::Digit => ch.is_ascii_digit(),
                    ClassItem::Word => ch.is_ascii_alphanumeric() || ch == '_',
                    ClassItem::Space => ch.is_whitespace(),
                });
                if *negated { !hit } else { hit }
            }
        }
    }
}

fn eq_ci(a: char, b: char) -> bool {
    a.eq_ignore_ascii_case(&b)
}

fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Insn {
    Char(CharMatcher),
    StartAnchor,
    EndAnchor,
    WordBoundary,
    NonWordBoundary,
    Jump(usize),
    Split(usize, usize),
    Match,
}

#[derive(Debug, Clone)]
pub struct CompiledRegex {
    raw: String,
    case_insensitive: bool,
    insns: Vec<Insn>,
    anchored_start: bool,
}

impl PartialEq for CompiledRegex {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw && self.case_insensitive == other.case_insensitive
    }
}

impl Eq for CompiledRegex {}

impl CompiledRegex {
    pub fn compile(pattern: &str, case_insensitive: bool) -> Result<Self, String> {
        if pattern.len() > MAX_REGEX_PATTERN_LEN {
            return Err(format!(
                "regex pattern exceeds max length {MAX_REGEX_PATTERN_LEN} bytes"
            ));
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = RegexParser {
            chars: &chars,
            pos: 0,
            ci: case_insensitive,
            insns: Vec::new(),
        };
        let entry = parser.parse_alt(false)?;
        if parser.pos != parser.chars.len() {
            return Err(format!(
                "unexpected trailing character '{}' in regex '{pattern}'",
                parser.chars[parser.pos]
            ));
        }
        let match_pc = parser.emit(Insn::Match)?;
        // Patch entry's trailing exits to Match.
        for pc in entry.exits {
            parser.patch_exit(pc, match_pc)?;
        }
        // Shift start if entry.start != 0 by recording entry.start at index 0? Better: store start
        // or prepend Jump if needed.
        let mut insns = parser.insns;
        if entry.start != 0 {
            if insns.len() >= MAX_REGEX_INSTRUCTIONS {
                return Err("regex exceeds max compiled instructions".into());
            }
            // Insert Jump(entry.start + 1) at index 0 by shifting targets.
            for insn in &mut insns {
                match insn {
                    Insn::Jump(t) => *t += 1,
                    Insn::Split(a, b) => {
                        *a += 1;
                        *b += 1;
                    }
                    _ => {}
                }
            }
            insns.insert(0, Insn::Jump(entry.start + 1));
        }
        let anchored_start = starts_with_start_anchor(&insns, 0);
        Ok(Self {
            raw: pattern.to_string(),
            case_insensitive,
            insns,
            anchored_start,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn is_match(&self, input: &str) -> bool {
        let chars: Vec<char> = input.chars().collect();
        if self.anchored_start {
            return self.matches_at(&chars, 0);
        }
        for start in 0..=chars.len() {
            if self.matches_at(&chars, start) {
                return true;
            }
        }
        false
    }

    fn matches_at(&self, chars: &[char], start_pos: usize) -> bool {
        let n = self.insns.len();
        let mut cur = vec![false; n];
        let mut next = vec![false; n];
        let mut seen = vec![false; n];
        let mut stack = Vec::with_capacity(16);

        self.add_state(0, chars, start_pos, &mut cur, &mut seen, &mut stack);
        if cur.iter().enumerate().any(|(pc, &on)| on && matches!(self.insns[pc], Insn::Match)) {
            return true;
        }
        for (idx, &ch) in chars.iter().enumerate().skip(start_pos) {
            next.fill(false);
            let mut any_next = false;
            for (pc, &active) in cur.iter().enumerate() {
                if !active {
                    continue;
                }
                if let Insn::Char(ref matcher) = self.insns[pc] {
                    if matcher.matches(ch) {
                        self.add_state(pc + 1, chars, idx + 1, &mut next, &mut seen, &mut stack);
                        any_next = true;
                    }
                }
            }
            std::mem::swap(&mut cur, &mut next);
            if cur
                .iter()
                .enumerate()
                .any(|(pc, &on)| on && matches!(self.insns[pc], Insn::Match))
            {
                return true;
            }
            if !any_next {
                break;
            }
        }
        false
    }

    fn add_state(
        &self,
        start_pc: usize,
        chars: &[char],
        pos: usize,
        out: &mut [bool],
        seen: &mut [bool],
        stack: &mut Vec<usize>,
    ) {
        seen.fill(false);
        stack.clear();
        stack.push(start_pc);
        while let Some(pc) = stack.pop() {
            if pc >= self.insns.len() || seen[pc] {
                continue;
            }
            seen[pc] = true;
            match &self.insns[pc] {
                Insn::Jump(t) => stack.push(*t),
                Insn::Split(a, b) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                Insn::StartAnchor => {
                    if pos == 0 {
                        stack.push(pc + 1);
                    }
                }
                Insn::EndAnchor => {
                    if pos == chars.len() {
                        stack.push(pc + 1);
                    }
                }
                Insn::WordBoundary => {
                    let prev_w = pos > 0 && is_word_char(chars[pos - 1]);
                    let next_w = pos < chars.len() && is_word_char(chars[pos]);
                    if prev_w != next_w {
                        stack.push(pc + 1);
                    }
                }
                Insn::NonWordBoundary => {
                    let prev_w = pos > 0 && is_word_char(chars[pos - 1]);
                    let next_w = pos < chars.len() && is_word_char(chars[pos]);
                    if prev_w == next_w {
                        stack.push(pc + 1);
                    }
                }
                Insn::Char(_) | Insn::Match => {
                    out[pc] = true;
                }
            }
        }
    }
}

fn starts_with_start_anchor(insns: &[Insn], mut pc: usize) -> bool {
    let mut hops = 0usize;
    while hops < 16 && pc < insns.len() {
        hops += 1;
        match insns[pc] {
            Insn::StartAnchor => return true,
            Insn::Jump(t) => pc = t,
            _ => return false,
        }
    }
    false
}

#[derive(Clone)]
struct Frag {
    start: usize,
    exits: Vec<usize>,
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    ci: bool,
    insns: Vec<Insn>,
}

impl<'a> RegexParser<'a> {
    fn emit(&mut self, insn: Insn) -> Result<usize, String> {
        if self.insns.len() >= MAX_REGEX_INSTRUCTIONS {
            return Err(format!(
                "regex exceeds max {MAX_REGEX_INSTRUCTIONS} compiled instructions"
            ));
        }
        let pc = self.insns.len();
        self.insns.push(insn);
        Ok(pc)
    }

    fn patch_exit(&mut self, pc: usize, target: usize) -> Result<(), String> {
        match self.insns.get_mut(pc) {
            Some(Insn::Jump(t)) => {
                *t = target;
                Ok(())
            }
            Some(Insn::Split(_, b)) => {
                *b = target;
                Ok(())
            }
            _ => Err("internal regex patch error".into()),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self, stop_on_rparen: bool) -> Result<Frag, String> {
        let mut branches = Vec::new();
        loop {
            let b = self.parse_concat(stop_on_rparen)?;
            branches.push(b);
            if self.peek() == Some('|') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if branches.len() == 1 {
            return Ok(branches.remove(0));
        }
        // Build right-leaning split chain.
        let mut iter = branches.into_iter().rev();
        let mut acc = iter.next().ok_or_else(|| "empty alternation".to_string())?;
        for left in iter {
            let sp = self.emit(Insn::Split(left.start, acc.start))?;
            let mut exits = left.exits;
            exits.extend(acc.exits);
            acc = Frag { start: sp, exits };
        }
        Ok(acc)
    }

    fn parse_concat(&mut self, stop_on_rparen: bool) -> Result<Frag, String> {
        let saved_ci = self.ci;
        let mut parts: Vec<Frag> = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || (stop_on_rparen && ch == ')') {
                break;
            }
            if ch == ')' {
                return Err("unmatched ')' in regex".into());
            }
            if self.try_consume_inline_flag()? {
                continue;
            }
            let atom_start_pos = self.pos;
            let frag = self.parse_atom()?;
            let repeated = self.parse_quantifier(frag, atom_start_pos)?;
            parts.push(repeated);
        }
        self.ci = saved_ci;
        if parts.is_empty() {
            let j = self.emit(Insn::Jump(usize::MAX))?;
            return Ok(Frag { start: j, exits: vec![j] });
        }
        let mut iter = parts.into_iter();
        let first = iter.next().ok_or_else(|| "empty concat".to_string())?;
        let start = first.start;
        let mut prev_exits = first.exits;
        for part in iter {
            for pc in prev_exits {
                self.patch_exit(pc, part.start)?;
            }
            prev_exits = part.exits;
        }
        Ok(Frag { start, exits: prev_exits })
    }

    fn try_consume_inline_flag(&mut self) -> Result<bool, String> {
        if self.chars.get(self.pos..self.pos + 2) != Some(&['(', '?']) {
            return Ok(false);
        }
        let mut p = self.pos + 2;
        let mut next_ci = self.ci;
        let mut neg = false;
        let mut saw_flag = false;
        while let Some(&c) = self.chars.get(p) {
            match c {
                'i' => {
                    next_ci = !neg;
                    saw_flag = true;
                    p += 1;
                }
                '-' if !neg => {
                    neg = true;
                    p += 1;
                }
                ')' if saw_flag => {
                    self.ci = next_ci;
                    self.pos = p + 1;
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    fn parse_atom(&mut self) -> Result<Frag, String> {
        let ch = self.peek().ok_or_else(|| "unexpected end of regex".to_string())?;
        match ch {
            '*' | '+' | '?' | '{' => {
                Err(format!("dangling quantifier '{ch}' in regex"))
            }
            '^' => {
                self.pos += 1;
                let a = self.emit(Insn::StartAnchor)?;
                let j = self.emit(Insn::Jump(usize::MAX))?;
                Ok(Frag { start: a, exits: vec![j] })
            }
            '$' => {
                self.pos += 1;
                let a = self.emit(Insn::EndAnchor)?;
                let j = self.emit(Insn::Jump(usize::MAX))?;
                Ok(Frag { start: a, exits: vec![j] })
            }
            '.' => {
                self.pos += 1;
                let c = self.emit(Insn::Char(CharMatcher::AnyExceptNewline))?;
                let j = self.emit(Insn::Jump(usize::MAX))?;
                Ok(Frag { start: c, exits: vec![j] })
            }
            '[' => self.parse_class(),
            '(' => {
                self.pos += 1;
                let saved_ci = self.ci;
                if self.chars.get(self.pos) == Some(&'?') {
                    self.pos += 1;
                    let mut neg = false;
                    let mut done_flags = false;
                    while let Some(fc) = self.peek() {
                        match fc {
                            ':' => {
                                self.pos += 1;
                                done_flags = true;
                                break;
                            }
                            'i' => {
                                self.ci = !neg;
                                self.pos += 1;
                            }
                            '-' if !neg => {
                                neg = true;
                                self.pos += 1;
                            }
                            _ => {
                                return Err(format!("unsupported group modifier '(?{fc}' in regex"));
                            }
                        }
                    }
                    if !done_flags {
                        return Err("unclosed '(?...' group in regex".into());
                    }
                }
                let inner = self.parse_alt(true)?;
                if self.peek() != Some(')') {
                    return Err("unclosed '(' in regex".into());
                }
                self.pos += 1;
                self.ci = saved_ci;
                Ok(inner)
            }
            '\\' => {
                self.pos += 1;
                let esc = self.peek().ok_or_else(|| "trailing '\\' in regex".to_string())?;
                self.pos += 1;
                match esc {
                    'b' => {
                        let b = self.emit(Insn::WordBoundary)?;
                        let j = self.emit(Insn::Jump(usize::MAX))?;
                        Ok(Frag { start: b, exits: vec![j] })
                    }
                    'B' => {
                        let b = self.emit(Insn::NonWordBoundary)?;
                        let j = self.emit(Insn::Jump(usize::MAX))?;
                        Ok(Frag { start: b, exits: vec![j] })
                    }
                    'd' => self.emit_char_frag(CharMatcher::Digit),
                    'D' => self.emit_char_frag(CharMatcher::NonDigit),
                    'w' => self.emit_char_frag(CharMatcher::Word),
                    'W' => self.emit_char_frag(CharMatcher::NonWord),
                    's' => self.emit_char_frag(CharMatcher::Space),
                    'S' => self.emit_char_frag(CharMatcher::NonSpace),
                    'n' => self.emit_char_frag(CharMatcher::Literal { ch: '\n', case_insensitive: false }),
                    'r' => self.emit_char_frag(CharMatcher::Literal { ch: '\r', case_insensitive: false }),
                    't' => self.emit_char_frag(CharMatcher::Literal { ch: '\t', case_insensitive: false }),
                    '0' => self.emit_char_frag(CharMatcher::Literal { ch: '\0', case_insensitive: false }),
                    other => self.emit_char_frag(CharMatcher::Literal {
                        ch: other,
                        case_insensitive: self.ci,
                    }),
                }
            }
            other => {
                self.pos += 1;
                self.emit_char_frag(CharMatcher::Literal {
                    ch: other,
                    case_insensitive: self.ci,
                })
            }
        }
    }

    fn emit_char_frag(&mut self, matcher: CharMatcher) -> Result<Frag, String> {
        let c = self.emit(Insn::Char(matcher))?;
        let j = self.emit(Insn::Jump(usize::MAX))?;
        Ok(Frag { start: c, exits: vec![j] })
    }

    fn parse_class(&mut self) -> Result<Frag, String> {
        self.pos += 1; // '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.pos += 1;
                return self.emit_char_frag(CharMatcher::Class {
                    negated,
                    items,
                    case_insensitive: self.ci,
                });
            }
            first = false;
            let item = self.parse_class_atom()?;
            if let Some(start_ch) = item.single_char() {
                if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                    self.pos += 1; // '-'
                    let end_item = self.parse_class_atom()?;
                    let Some(end_ch) = end_item.single_char() else {
                        return Err("invalid character class range".into());
                    };
                    if start_ch > end_ch {
                        return Err(format!(
                            "inverted character range '{start_ch}-{end_ch}' in regex"
                        ));
                    }
                    items.push(ClassItem::Range(start_ch, end_ch));
                    continue;
                }
            }
            items.push(item);
        }
        Err("unclosed '[' in regex".into())
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, String> {
        let ch = self.peek().ok_or_else(|| "unclosed '[' in regex".to_string())?;
        self.pos += 1;
        if ch != '\\' {
            return Ok(ClassItem::Single(ch));
        }
        let esc = self.peek().ok_or_else(|| "trailing '\\' in character class".to_string())?;
        self.pos += 1;
        Ok(match esc {
            'd' => ClassItem::Digit,
            'w' => ClassItem::Word,
            's' => ClassItem::Space,
            'n' => ClassItem::Single('\n'),
            'r' => ClassItem::Single('\r'),
            't' => ClassItem::Single('\t'),
            '0' => ClassItem::Single('\0'),
            other => ClassItem::Single(other),
        })
    }

    fn parse_quantifier(&mut self, frag: Frag, atom_start_pos: usize) -> Result<Frag, String> {
        let Some(q) = self.peek() else {
            return Ok(frag);
        };
        let frag = match q {
            '?' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let sp = self.emit(Insn::Split(frag.start, usize::MAX))?;
                let mut exits = frag.exits;
                exits.push(sp);
                Frag { start: sp, exits }
            }
            '*' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let sp = self.emit(Insn::Split(frag.start, usize::MAX))?;
                for pc in frag.exits {
                    self.patch_exit(pc, sp)?;
                }
                Frag { start: sp, exits: vec![sp] }
            }
            '+' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let sp = self.emit(Insn::Split(frag.start, usize::MAX))?;
                for pc in frag.exits {
                    self.patch_exit(pc, sp)?;
                }
                Frag { start: frag.start, exits: vec![sp] }
            }
            '{' => {
                let atom_end_pos = self.pos;
                let (min, max) = self.parse_brace_bounds()?;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                if max.is_some_and(|mx| mx > MAX_REGEX_REPEAT) || min > MAX_REGEX_REPEAT {
                    return Err(format!(
                        "regex repetition bound exceeds max {MAX_REGEX_REPEAT}"
                    ));
                }
                let atom_slice = &self.chars[atom_start_pos..atom_end_pos];
                self.expand_repeat(frag, atom_slice, min, max)?
            }
            _ => return Ok(frag),
        };
        if matches!(self.peek(), Some('*' | '+' | '?' | '{')) {
            return Err("nested quantifier without grouping in regex".into());
        }
        Ok(frag)
    }

    fn parse_brace_bounds(&mut self) -> Result<(usize, Option<usize>), String> {
        self.pos += 1; // '{'
        let min = self.read_uint().ok_or_else(|| "invalid '{...}' quantifier in regex".to_string())?;
        let max = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(min)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let mx = self.read_uint().ok_or_else(|| "invalid '{m,n}' upper bound in regex".to_string())?;
                    if self.peek() != Some('}') {
                        return Err("unclosed '{m,n}' quantifier in regex".into());
                    }
                    self.pos += 1;
                    if mx < min {
                        return Err(format!("invalid regex quantifier {{{min},{mx}}}: max < min"));
                    }
                    Some(mx)
                }
            }
            _ => return Err("invalid '{...}' quantifier in regex".into()),
        };
        Ok((min, max))
    }

    fn read_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val = 0usize;
        while let Some(c) = self.peek() {
            if let Some(d) = c.to_digit(10) {
                val = val.checked_mul(10)?.checked_add(d as usize)?;
                self.pos += 1;
            } else {
                break;
            }
        }
        (self.pos > start).then_some(val)
    }

    fn clone_atom(&mut self, atom_chars: &'a [char]) -> Result<Frag, String> {
        let saved_chars = self.chars;
        let saved_pos = self.pos;
        self.chars = atom_chars;
        self.pos = 0;
        let res = self.parse_atom();
        self.chars = saved_chars;
        self.pos = saved_pos;
        res
    }

    fn expand_repeat(
        &mut self,
        first_frag: Frag,
        atom_chars: &'a [char],
        min: usize,
        max: Option<usize>,
    ) -> Result<Frag, String> {
        let mut parts: Vec<Frag> = Vec::new();
        let mut used_first = false;
        if min == 0 && max == Some(0) {
            let j = self.emit(Insn::Jump(usize::MAX))?;
            return Ok(Frag { start: j, exits: vec![j] });
        }
        for _ in 0..min {
            let f = if !used_first {
                used_first = true;
                first_frag.clone()
            } else {
                self.clone_atom(atom_chars)?
            };
            parts.push(f);
        }
        match max {
            Some(mx) => {
                for _ in min..mx {
                    let f = if !used_first {
                        used_first = true;
                        first_frag.clone()
                    } else {
                        self.clone_atom(atom_chars)?
                    };
                    let sp = self.emit(Insn::Split(f.start, usize::MAX))?;
                    let mut exits = f.exits;
                    exits.push(sp);
                    parts.push(Frag { start: sp, exits });
                }
            }
            None => {
                let f = if !used_first {
                    first_frag.clone()
                } else {
                    self.clone_atom(atom_chars)?
                };
                let sp = self.emit(Insn::Split(f.start, usize::MAX))?;
                for pc in f.exits {
                    self.patch_exit(pc, sp)?;
                }
                parts.push(Frag { start: sp, exits: vec![sp] });
            }
        }
        let mut iter = parts.into_iter();
        let first = iter.next().ok_or_else(|| "empty repeat".to_string())?;
        let start = first.start;
        let mut prev_exits = first.exits;
        for p in iter {
            for pc in prev_exits {
                self.patch_exit(pc, p.start)?;
            }
            prev_exits = p.exits;
        }
        Ok(Frag { start, exits: prev_exits })
    }
}

impl ClassItem {
    fn single_char(&self) -> Option<char> {
        match self {
            Self::Single(c) => Some(*c),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded path / glob normalization & overlap (zero external crates)
// ---------------------------------------------------------------------------

pub fn normalize_lock_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(format!("invalid lock path '{raw}': control bytes are forbidden"));
    }
    if trimmed.len() > MAX_GLOB_LEN {
        return Err(format!("path glob exceeds max length {MAX_GLOB_LEN}"));
    }
    let unified = trimmed.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(format!(
                    "invalid lock path '{raw}': parent-directory '..' segments are forbidden"
                ));
            }
            "**" if segs.last().copied() == Some("**") => continue,
            other => segs.push(other),
        }
    }
    if segs.len() > MAX_GLOB_SEGMENTS {
        return Err(format!("path glob '{raw}' exceeds max {MAX_GLOB_SEGMENTS} segments"));
    }
    Ok(segs.join("/"))
}

pub fn validate_lock_glob(pat: &str) -> Result<(), String> {
    let norm = normalize_lock_path(pat)?;
    if norm.is_empty() {
        return Err("lock path glob must not be empty".into());
    }
    for seg in norm.split('/') {
        validate_glob_segment(seg)?;
    }
    Ok(())
}

fn validate_glob_segment(seg: &str) -> Result<(), String> {
    let chars: Vec<char> = seg.chars().collect();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    return Err(format!("trailing '\\' in glob segment '{seg}'"));
                }
            }
            '[' => {
                i += 1;
                if i < chars.len() && matches!(chars[i], '!' | '^') {
                    i += 1;
                }
                let start = i;
                while i < chars.len() && !(chars[i] == ']' && i > start) {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(format!("unclosed '[' in glob segment '{seg}'"));
                }
            }
            '{' => {
                brace_depth += 1;
                if brace_depth > 2 {
                    return Err(format!("excessive brace nesting in glob segment '{seg}'"));
                }
            }
            '}' => {
                if brace_depth == 0 {
                    return Err(format!("unmatched '}}' in glob segment '{seg}'"));
                }
                brace_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    if brace_depth != 0 {
        return Err(format!("unclosed '{{' in glob segment '{seg}'"));
    }
    Ok(())
}

pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let (Ok(ca), Ok(cb)) = (normalize_lock_path(a), normalize_lock_path(b)) else {
        return true;
    };
    if ca.is_empty() || cb.is_empty() {
        return false;
    }
    if ca == cb {
        return true;
    }
    let a_glob = is_glob(&ca);
    let b_glob = is_glob(&cb);
    if !a_glob && !b_glob {
        return is_dir_prefix(&ca, &cb) || is_dir_prefix(&cb, &ca);
    }
    let sa: Vec<&str> = ca.split('/').collect();
    let sb: Vec<&str> = cb.split('/').collect();
    if segments_intersect(&sa, &sb) {
        return true;
    }
    if !a_glob {
        let mut a_desc = sa;
        a_desc.push("**");
        return segments_intersect(&a_desc, &sb);
    }
    if !b_glob {
        let mut b_desc = sb;
        b_desc.push("**");
        return segments_intersect(&sa, &b_desc);
    }
    false
}

fn is_glob(s: &str) -> bool {
    s.bytes().any(|c| matches!(c, b'*' | b'?' | b'[' | b'{'))
}

fn is_dir_prefix(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

fn segments_intersect(a: &[&str], b: &[&str]) -> bool {
    let m = a.len();
    let n = b.len();
    let stride = n + 1;
    let mut dp = vec![false; (m + 1) * stride];
    dp[m * stride + n] = true;
    for i in (0..=m).rev() {
        for j in (0..=n).rev() {
            if i == m && j == n {
                continue;
            }
            let mut ok = false;
            if i < m && a[i] == "**" {
                ok = dp[(i + 1) * stride + j] || (j < n && dp[i * stride + j + 1]);
            }
            if !ok && j < n && b[j] == "**" {
                ok = dp[i * stride + j + 1] || (i < m && dp[(i + 1) * stride + j]);
            }
            if !ok && i < m && j < n && a[i] != "**" && b[j] != "**" {
                ok = seg_overlap(a[i], b[j]) && dp[(i + 1) * stride + j + 1];
            }
            dp[i * stride + j] = ok;
        }
    }
    dp[0]
}

fn seg_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "*" || b == "*" {
        return true;
    }
    if !is_glob(a) {
        return glob_seg_matches(b, a);
    }
    if !is_glob(b) {
        return glob_seg_matches(a, b);
    }
    // Both contain glob syntax: expand simple brace sets and compare literal prefix/suffix.
    let exp_a = expand_braces_bounded(a);
    let exp_b = expand_braces_bounded(b);
    for ea in &exp_a {
        for eb in &exp_b {
            let pa = ea.split(['*', '?', '[']).next().unwrap_or("");
            let pb = eb.split(['*', '?', '[']).next().unwrap_or("");
            if !(pa.starts_with(pb) || pb.starts_with(pa)) {
                continue;
            }
            let sa = ea.rsplit(['*', '?', ']']).next().unwrap_or("");
            let sb = eb.rsplit(['*', '?', ']']).next().unwrap_or("");
            if sa.ends_with(sb) || sb.ends_with(sa) {
                return true;
            }
        }
    }
    false
}

fn expand_braces_bounded(seg: &str) -> Vec<String> {
    let Some(open) = seg.find('{') else {
        return vec![seg.to_string()];
    };
    let Some(rel_close) = seg[open + 1..].find('}') else {
        return vec![seg.to_string()];
    };
    let close = open + 1 + rel_close;
    let prefix = &seg[..open];
    let suffix = &seg[close + 1..];
    let mut out = BTreeSet::new();
    for branch in seg[open + 1..close].split(',').take(MAX_GLOB_BRACE_BRANCHES) {
        out.insert(format!("{prefix}{branch}{suffix}"));
    }
    out.into_iter().collect()
}

pub fn glob_seg_matches(pat: &str, text: &str) -> bool {
    let branches = expand_braces_bounded(pat);
    let t: Vec<char> = text.chars().collect();
    branches.iter().any(|b| glob_seg_no_brace_matches(b, &t))
}

fn glob_seg_no_brace_matches(pat: &str, t: &[char]) -> bool {
    let p: Vec<char> = pat.chars().collect();
    glob_seg_forward(&p, t)
}

fn glob_seg_forward(p: &[char], t: &[char]) -> bool {
    // Iterative token-based DP.
    enum Tok {
        Star,
        Any,
        Lit(char),
        Class(bool, Vec<(char, char)>),
    }
    let mut toks = Vec::new();
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            '*' => {
                if !matches!(toks.last(), Some(Tok::Star)) {
                    toks.push(Tok::Star);
                }
                i += 1;
            }
            '?' => {
                toks.push(Tok::Any);
                i += 1;
            }
            '[' => {
                if let Some(parsed) = parse_glob_class(p, i) {
                    toks.push(Tok::Class(parsed.negated, parsed.ranges));
                    i = parsed.close_idx + 1;
                } else {
                    toks.push(Tok::Lit('['));
                    i += 1;
                }
            }
            '\\' if i + 1 < p.len() => {
                toks.push(Tok::Lit(p[i + 1]));
                i += 2;
            }
            c => {
                toks.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    let n = t.len();
    let mut cur = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    cur[0] = true;
    for tok in &toks {
        next.fill(false);
        match tok {
            Tok::Star => {
                let mut seen = false;
                for j in 0..=n {
                    seen |= cur[j];
                    next[j] = seen;
                }
            }
            Tok::Any => {
                next[1..=n].copy_from_slice(&cur[..n]);
            }
            Tok::Lit(c) => {
                for j in 0..n {
                    if t[j] == *c {
                        next[j + 1] = cur[j];
                    }
                }
            }
            Tok::Class(neg, ranges) => {
                for j in 0..n {
                    let ch = t[j];
                    let hit = ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi);
                    if hit != *neg {
                        next[j + 1] = cur[j];
                    }
                }
            }
        }
        std::mem::swap(&mut cur, &mut next);
    }
    cur[n]
}

struct GlobClassParse {
    close_idx: usize,
    negated: bool,
    ranges: Vec<(char, char)>,
}

fn parse_glob_class(p: &[char], open_idx: usize) -> Option<GlobClassParse> {
    let mut i = open_idx + 1;
    let negated = if i < p.len() && matches!(p[i], '!' | '^') {
        i += 1;
        true
    } else {
        false
    };
    let start = i;
    let mut ranges = Vec::new();
    while i < p.len() {
        if p[i] == ']' && i > start {
            return Some(GlobClassParse {
                close_idx: i,
                negated,
                ranges,
            });
        }
        let c = if p[i] == '\\' && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            p[i]
        };
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let hi = p[i + 2];
            ranges.push((c.min(hi), c.max(hi)));
            i += 3;
        } else {
            ranges.push((c, c));
            i += 1;
        }
    }
    None
}
