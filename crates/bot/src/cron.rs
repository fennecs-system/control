//! Pure calendar cron expression parser, TZif v2/v3 timezone resolver, and
//! deterministic DST-aware next-occurrence evaluator. Zero I/O, zero external
//! dependencies, zero global `TZ` mutation.
//!
//! ## DST semantics
//! - **Spring-forward gap** (a local wall-clock time that does not exist because
//!   clocks jumped forward): skipped; the schedule advances to the next valid
//!   matching local minute.
//! - **Fall-back repeat** (a local wall-clock time that occurs twice because
//!   clocks moved backward): fires **once** at the **first** (pre-transition)
//!   UTC instant, never twice.

use std::fmt;

/// Maximum number of years searched ahead for the next matching calendar date
/// (28 years covers every leap-year + day-of-week cycle in the Gregorian calendar).
const MAX_SEARCH_YEARS: i32 = 28;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: i64 = 86_400;

/// Standard 5-field POSIX cron expression (`minute hour dom month dow`) or
/// shorthand alias (`@hourly`, `@daily`, `@weekly`, `@monthly`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronExpr {
    raw: String,
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_wildcard: bool,
    dow_wildcard: bool,
}

#[cfg(feature = "serde")]
impl serde::Serialize for CronExpr {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for CronExpr {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for CronExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl CronExpr {
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let trimmed = input.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err("Cron expression must be 1–128 characters.");
        }
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(
                "Cron expression must have 5 fields (minute hour dom month dow) or @hourly/@daily/@weekly/@monthly.",
            );
        }
        let (minutes, _) = parse_field(fields[0], 0, 59, &[], false)?;
        let (hours, _) = parse_field(fields[1], 0, 23, &[], false)?;
        let (dom, dom_wildcard) = parse_field(fields[2], 1, 31, &[], false)?;
        let (months, _) = parse_field(fields[3], 1, 12, MONTH_NAMES, false)?;
        let (dow, dow_wildcard) = parse_field(fields[4], 0, 7, DOW_NAMES, true)?;

        // Reject calendar combinations that can never exist (for example Feb 30/31 or Apr 31)
        // when day-of-week is wildcarded (so day-of-month is mandatory).
        if !dom_wildcard && dow_wildcard {
            let mut possible = false;
            for month in 1u8..=12 {
                if (months & (1u64 << month)) != 0 {
                    let max_days = max_days_in_month(month);
                    for day in 1u8..=max_days {
                        if (dom & (1u64 << day)) != 0 {
                            possible = true;
                            break;
                        }
                    }
                }
            }
            if !possible {
                return Err("Cron expression specifies an impossible calendar date (e.g. Feb 30/31 or Apr 31).");
            }
        }

        Ok(Self {
            raw: trimmed.to_owned(),
            minutes,
            hours: hours as u32,
            dom: dom as u32,
            months: months as u16,
            dow: (dow & 0x7f) as u8,
            dom_wildcard,
            dow_wildcard,
        })
    }

    fn matches_month(&self, month: u8) -> bool {
        (self.months & (1u16 << month)) != 0
    }

    fn matches_day(&self, day: u8, weekday: u8) -> bool {
        let dom_hit = (self.dom & (1u32 << day)) != 0;
        let dow_hit = (self.dow & (1u8 << weekday)) != 0;
        // Standard Vixie cron semantics: `*` or `*/step` sets the wildcard bit and combines
        // with AND (`dom && dow`); two explicitly restricted fields combine with OR (`dom || dow`).
        if self.dom_wildcard || self.dow_wildcard {
            dom_hit && dow_hit
        } else {
            dom_hit || dow_hit
        }
    }

    fn matches_hour(&self, hour: u8) -> bool {
        (self.hours & (1u32 << hour)) != 0
    }

    fn matches_minute(&self, minute: u8) -> bool {
        (self.minutes & (1u64 << minute)) != 0
    }

    /// Next UTC timestamp (ms since Unix epoch) strictly after `after_ms`.
    pub fn next_after(&self, tz: &Timezone, after_ms: u64) -> Option<u64> {
        let after_secs = i64::try_from(after_ms / 1_000).ok()?;
        let start_utc = (after_secs / SECONDS_PER_MINUTE + 1).checked_mul(SECONDS_PER_MINUTE)?;
        let start_offset = i64::from(tz.offset_at(start_utc));
        let start_local = start_utc.checked_add(start_offset)?;
        let (mut year, mut month, mut day, mut hour, mut minute) = civil_from_unix_secs(start_local);
        let max_year = year.saturating_add(MAX_SEARCH_YEARS);

        while year <= max_year {
            if !self.matches_month(month) {
                if let Some(next_month) = next_set_bit(u64::from(self.months), month + 1, 12) {
                    month = next_month;
                } else {
                    year += 1;
                    month = next_set_bit(u64::from(self.months), 1, 12)?;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }

            let dim = days_in_month(year, month);
            if day > dim {
                day = 1;
                hour = 0;
                minute = 0;
                month += 1;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
                continue;
            }

            let wd = weekday_of(year, month, day);
            if !self.matches_day(day, wd) {
                day += 1;
                hour = 0;
                minute = 0;
                continue;
            }

            if !self.matches_hour(hour) {
                if let Some(next_hour) = next_set_bit(u64::from(self.hours), hour + 1, 23) {
                    hour = next_hour;
                    minute = 0;
                } else {
                    day += 1;
                    hour = 0;
                    minute = 0;
                }
                continue;
            }

            if !self.matches_minute(minute) {
                if let Some(next_min) = next_set_bit(self.minutes, minute + 1, 59) {
                    minute = next_min;
                } else if let Some(next_hour) = next_set_bit(u64::from(self.hours), hour + 1, 23) {
                    hour = next_hour;
                    minute = next_set_bit(self.minutes, 0, 59)?;
                } else {
                    day += 1;
                    hour = 0;
                    minute = 0;
                }
                continue;
            }

            // Local wall-clock candidate matches every cron field. Resolve against TZ DST rules.
            let local_secs = unix_secs_from_civil(year, month, day, hour, minute);
            match tz.resolve_local(local_secs) {
                LocalResolution::Unique(utc) => {
                    let utc_ms = u64::try_from(utc).ok()?.checked_mul(1_000)?;
                    if utc_ms > after_ms {
                        return Some(utc_ms);
                    }
                    // Advance one local minute.
                    advance_minute(&mut year, &mut month, &mut day, &mut hour, &mut minute);
                }
                LocalResolution::Ambiguous { first, .. } => {
                    // Fall-back repeat: fire once on the FIRST occurrence only.
                    let utc_ms = u64::try_from(first).ok()?.checked_mul(1_000)?;
                    if utc_ms > after_ms {
                        return Some(utc_ms);
                    }
                    // Already passed the first occurrence; skip the repeated second occurrence.
                    advance_minute(&mut year, &mut month, &mut day, &mut hour, &mut minute);
                }
                LocalResolution::Gap { next_valid_utc } => {
                    // Spring-forward gap: nonexistent local time is skipped; jump to the first
                    // valid local minute at or after the post-gap UTC instant.
                    let jump_utc = next_valid_utc.max(start_utc);
                    let jump_local = jump_utc.checked_add(i64::from(tz.offset_at(jump_utc)))?;
                    let next_civil = civil_from_unix_secs(jump_local);
                    if next_civil <= (year, month, day, hour, minute) {
                        advance_minute(&mut year, &mut month, &mut day, &mut hour, &mut minute);
                    } else {
                        (year, month, day, hour, minute) = next_civil;
                    }
                }
            }
        }
        None
    }

    /// Preview the next `count` UTC fire timestamps strictly after `after_ms`.
    pub fn next_runs(&self, tz: &Timezone, after_ms: u64, count: usize) -> Vec<u64> {
        let mut out = Vec::with_capacity(count);
        let mut cursor = after_ms;
        for _ in 0..count {
            let Some(next) = self.next_after(tz, cursor) else {
                break;
            };
            out.push(next);
            cursor = next;
        }
        out
    }

    /// Given an overdue `first_due_ms <= now_ms`, return `(latest_due_ms, had_earlier_skipped)`
    /// where `latest_due_ms` is the single most recent scheduled occurrence in
    /// `[first_due_ms, now_ms]` and `had_earlier_skipped` indicates whether one
    /// or more earlier occurrences in that interval were superseded.
    pub fn latest_due_in(&self, tz: &Timezone, first_due_ms: u64, now_ms: u64) -> (Option<u64>, bool) {
        if first_due_ms > now_ms {
            return (None, false);
        }
        // Fast-forward cleanly if downtime spans a very long period (cap direct step scan at 2048).
        const MAX_DIRECT_STEPS: u64 = 2048;
        let mut latest = first_due_ms;
        let mut skipped = false;
        for _ in 0..MAX_DIRECT_STEPS {
            match self.next_after(tz, latest) {
                Some(next) if next <= now_ms => {
                    latest = next;
                    skipped = true;
                }
                _ => return (Some(latest), skipped),
            }
        }
        // Downtime spanned >2048 occurrences: jump near `now_ms` (search back in expanding windows
        // up to 366 days) so we still find the exact latest occurrence in O(1) time.
        let windows_ms = [
            3_600_000u64,                                 // 1 hour
            86_400_000,                                   // 1 day
            7 * 86_400_000,                               // 1 week
            31 * 86_400_000,                              // 1 month
            366 * 86_400_000,                             // 1 year
            4 * 366 * 86_400_000,                         // 4 years (leap cycle)
            (MAX_SEARCH_YEARS as u64) * 366 * 86_400_000, // full 28-year Gregorian cycle
        ];
        for window in windows_ms {
            let probe = now_ms.saturating_sub(window).max(latest);
            let mut found = None;
            let mut cursor = probe.saturating_sub(1);
            while let Some(next) = self.next_after(tz, cursor) {
                if next > now_ms {
                    break;
                }
                found = Some(next);
                cursor = next;
            }
            if let Some(hit) = found {
                return (Some(hit), true);
            }
        }
        (Some(latest), skipped)
    }
}

/// Pure, serializable timezone representation (UTC, fixed offset, or parsed TZif v2/v3 rules).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(tag = "kind", rename_all = "snake_case")
)]
pub enum Timezone {
    #[default]
    Utc,
    FixedOffset {
        minutes: i16,
    },
    Tzif {
        name: String,
        transitions: Vec<TzTransition>,
        default_offset_seconds: i32,
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        posix_tail: Option<PosixTz>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TzTransition {
    pub utc_seconds: i64,
    pub offset_seconds: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PosixTz {
    pub std_offset_seconds: i32,
    pub dst_offset_seconds: Option<i32>,
    pub dst_start: Option<PosixRule>,
    pub dst_end: Option<PosixRule>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(tag = "kind", rename_all = "snake_case")
)]
pub enum PosixRule {
    MonthWeekDay {
        month: u8,
        week: u8,
        weekday: u8,
        time_seconds: i32,
    },
    /// `Jn`: 1-based Julian day (1..=365), never counting Feb 29.
    Julian1 { day: u16, time_seconds: i32 },
    /// `n`: 0-based Julian day (0..=365), counting Feb 29 on leap years.
    ZeroBasedDay { day: u16, time_seconds: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalResolution {
    Unique(i64),
    Ambiguous { first: i64, second: i64 },
    Gap { next_valid_utc: i64 },
}

impl Timezone {
    pub fn fixed_offset(minutes: i16) -> Result<Self, &'static str> {
        if !(-720..=840).contains(&minutes) {
            return Err("UTC offset must be between -720 and +840 minutes.");
        }
        if minutes == 0 {
            Ok(Self::Utc)
        } else {
            Ok(Self::FixedOffset { minutes })
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Utc => "UTC".into(),
            Self::FixedOffset { minutes } => format_offset(*minutes),
            Self::Tzif { name, .. } => name.clone(),
        }
    }

    /// Parse standard fixed-offset strings (`"UTC"`, `"Z"`, `"+10:00"`, `"-05:30"`).
    pub fn parse_fixed(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if s.eq_ignore_ascii_case("UTC") || s.eq_ignore_ascii_case("Etc/UTC") || s == "Z" {
            return Some(Self::Utc);
        }
        let bytes = s.as_bytes();
        if bytes.len() == 6 && (bytes[0] == b'+' || bytes[0] == b'-') && bytes[3] == b':' {
            let sign: i16 = if bytes[0] == b'-' { -1 } else { 1 };
            let hh: i16 = s[1..3].parse().ok()?;
            let mm: i16 = s[4..6].parse().ok()?;
            if mm < 60 {
                return Self::fixed_offset(sign * (hh * 60 + mm)).ok();
            }
        }
        None
    }

    /// Parse raw TZif (v1/v2/v3) file bytes (e.g. from `/usr/share/zoneinfo/<IANA>`)
    /// into a pure `Timezone::Tzif` with zero host I/O.
    pub fn parse_tzif(name: String, bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
            return Err("Invalid TZif timezone data.");
        }
        let version = bytes[4];
        let v1_len = tzif_block_len(bytes, 0, false)?;
        let (transitions, default_offset_seconds, posix_tail) = if version == b'2' || version == b'3' {
            let v2_start = v1_len;
            if bytes.len() < v2_start + 44 || &bytes[v2_start..v2_start + 4] != b"TZif" {
                return Err("Invalid TZif v2/v3 second header.");
            }
            let (trans, def_off, v2_end) = parse_tzif_block(bytes, v2_start, true)?;
            let footer_raw = bytes
                .get(v2_end..)
                .and_then(|tail| std::str::from_utf8(tail).ok())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let footer = match footer_raw {
                Some(raw) => Some(parse_posix_tz(raw).ok_or("Unsupported TZif POSIX TZ footer rule.")?),
                None => None,
            };
            (trans, def_off, footer)
        } else {
            let (trans, def_off, _) = parse_tzif_block(bytes, 0, false)?;
            (trans, def_off, None)
        };
        Ok(Self::Tzif {
            name,
            transitions,
            default_offset_seconds,
            posix_tail,
        })
    }

    /// UTC offset in seconds at the given UTC Unix timestamp.
    pub fn offset_at(&self, utc_seconds: i64) -> i32 {
        match self {
            Self::Utc => 0,
            Self::FixedOffset { minutes } => i32::from(*minutes) * 60,
            Self::Tzif {
                transitions,
                default_offset_seconds,
                posix_tail,
                ..
            } => {
                if transitions.is_empty() {
                    return posix_tail
                        .as_ref()
                        .map_or(*default_offset_seconds, |p| p.offset_at(utc_seconds));
                }
                let idx = transitions.partition_point(|t| t.utc_seconds <= utc_seconds);
                if idx == 0 {
                    *default_offset_seconds
                } else if idx == transitions.len()
                    && let Some(posix) = posix_tail
                {
                    posix.offset_at(utc_seconds)
                } else {
                    transitions[idx - 1].offset_seconds
                }
            }
        }
    }

    /// Resolve a local wall-clock timestamp (seconds since 1970-01-01 00:00:00 local)
    /// into a UTC timestamp, explicitly classifying DST gaps and fall-back repeats.
    pub fn resolve_local(&self, local_secs: i64) -> LocalResolution {
        match self {
            Self::Utc => LocalResolution::Unique(local_secs),
            Self::FixedOffset { minutes } => LocalResolution::Unique(local_secs - i64::from(*minutes) * 60),
            Self::Tzif { .. } => {
                // Probe offsets slightly before and after the approximate UTC time
                // (24h span covers any real-world DST shift, which is at most 2 hours).
                let off_before = i64::from(self.offset_at(local_secs - SECONDS_PER_DAY));
                let off_after = i64::from(self.offset_at(local_secs + SECONDS_PER_DAY));
                let off_mid = i64::from(self.offset_at(local_secs - off_before));

                let mut candidates: Vec<i64> = Vec::with_capacity(3);
                for off in [off_before, off_mid, off_after] {
                    let cand_utc = local_secs - off;
                    if i64::from(self.offset_at(cand_utc)) == off && !candidates.contains(&cand_utc) {
                        candidates.push(cand_utc);
                    }
                }
                candidates.sort_unstable();
                match candidates.as_slice() {
                    [only] => LocalResolution::Unique(*only),
                    [first, second, ..] => LocalResolution::Ambiguous {
                        first: *first,
                        second: *second,
                    },
                    [] => {
                        // Spring-forward gap: find the exact transition instant where offset jumped.
                        let low = local_secs - off_after.max(off_before) - SECONDS_PER_HOUR;
                        let high = local_secs - off_after.min(off_before) + SECONDS_PER_HOUR;
                        let next_valid_utc = self.find_gap_end(low, high, off_before as i32);
                        LocalResolution::Gap { next_valid_utc }
                    }
                }
            }
        }
    }

    fn find_gap_end(&self, mut low: i64, mut high: i64, pre_offset: i32) -> i64 {
        while low < high {
            let mid = low + (high - low) / 2;
            if self.offset_at(mid) == pre_offset {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        // Round up to the next whole minute if not already aligned.
        let rem = low.rem_euclid(SECONDS_PER_MINUTE);
        if rem == 0 {
            low
        } else {
            low + (SECONDS_PER_MINUTE - rem)
        }
    }
}

impl PosixTz {
    fn offset_at(&self, utc_seconds: i64) -> i32 {
        let (Some(dst_off), Some(start), Some(end)) = (self.dst_offset_seconds, self.dst_start, self.dst_end) else {
            return self.std_offset_seconds;
        };
        let (year, _, _, _, _) = civil_from_unix_secs(utc_seconds + i64::from(self.std_offset_seconds));
        let start_utc = start.to_utc_seconds(year, self.std_offset_seconds);
        let end_utc = end.to_utc_seconds(year, dst_off);
        let in_dst = if start_utc < end_utc {
            // Northern hemisphere (e.g. Mar -> Nov)
            utc_seconds >= start_utc && utc_seconds < end_utc
        } else {
            // Southern hemisphere (e.g. Oct -> Apr)
            utc_seconds >= start_utc || utc_seconds < end_utc
        };
        if in_dst { dst_off } else { self.std_offset_seconds }
    }
}

impl PosixRule {
    fn to_utc_seconds(self, year: i32, active_offset_seconds: i32) -> i64 {
        let (local_midnight, time_seconds) = match self {
            Self::MonthWeekDay {
                month,
                week,
                weekday,
                time_seconds,
            } => {
                let day = nth_weekday_of_month(year, month, week, weekday);
                (unix_secs_from_civil(year, month, day, 0, 0), time_seconds)
            }
            Self::Julian1 { day, time_seconds } => {
                // Jn: 1..=365 ignoring Feb 29; on leap years days >= 60 (Mar 1) shift +1 day.
                let jan1_days = days_from_civil(year, 1, 1);
                let leap_extra = if is_leap_year(year) && day >= 60 { 1 } else { 0 };
                let target_days = jan1_days + i64::from(day - 1) + leap_extra;
                (target_days * SECONDS_PER_DAY, time_seconds)
            }
            Self::ZeroBasedDay { day, time_seconds } => {
                let jan1_days = days_from_civil(year, 1, 1);
                let target_days = jan1_days + i64::from(day);
                (target_days * SECONDS_PER_DAY, time_seconds)
            }
        };
        local_midnight + i64::from(time_seconds) - i64::from(active_offset_seconds)
    }
}

// ---------------------------------------------------------------------------
// TZif binary parser & POSIX TZ footer parser
// ---------------------------------------------------------------------------

fn read_be_u32(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let slice: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or("Truncated TZif header.")?
        .try_into()
        .map_err(|_| "Truncated TZif header.")?;
    Ok(u32::from_be_bytes(slice))
}

fn read_be_i32(bytes: &[u8], offset: usize) -> Result<i32, &'static str> {
    let slice: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or("Truncated TZif data.")?
        .try_into()
        .map_err(|_| "Truncated TZif data.")?;
    Ok(i32::from_be_bytes(slice))
}

fn read_be_i64(bytes: &[u8], offset: usize) -> Result<i64, &'static str> {
    let slice: [u8; 8] = bytes
        .get(offset..offset + 8)
        .ok_or("Truncated TZif v2 data.")?
        .try_into()
        .map_err(|_| "Truncated TZif v2 data.")?;
    Ok(i64::from_be_bytes(slice))
}

fn tzif_block_len(bytes: &[u8], start: usize, is_64: bool) -> Result<usize, &'static str> {
    let isutcnt = read_be_u32(bytes, start + 20)? as usize;
    let isstdcnt = read_be_u32(bytes, start + 24)? as usize;
    let leapcnt = read_be_u32(bytes, start + 28)? as usize;
    let timecnt = read_be_u32(bytes, start + 32)? as usize;
    let typecnt = read_be_u32(bytes, start + 36)? as usize;
    let charcnt = read_be_u32(bytes, start + 40)? as usize;
    if typecnt == 0 || timecnt > 4096 || typecnt > 256 {
        return Err("Unsupported TZif table dimensions.");
    }
    let time_size = if is_64 { 8 } else { 4 };
    let leap_size = if is_64 { 12 } else { 8 };
    let len = 44usize
        .checked_add(timecnt * (time_size + 1))
        .and_then(|n| n.checked_add(typecnt * 6))
        .and_then(|n| n.checked_add(charcnt))
        .and_then(|n| n.checked_add(leapcnt * leap_size))
        .and_then(|n| n.checked_add(isstdcnt))
        .and_then(|n| n.checked_add(isutcnt))
        .ok_or("TZif length overflow.")?;
    if start.checked_add(len).is_none_or(|end| end > bytes.len()) {
        return Err("Truncated TZif block.");
    }
    Ok(len)
}

fn parse_tzif_block(bytes: &[u8], start: usize, is_64: bool) -> Result<(Vec<TzTransition>, i32, usize), &'static str> {
    let block_len = tzif_block_len(bytes, start, is_64)?;
    let timecnt = read_be_u32(bytes, start + 32)? as usize;
    let typecnt = read_be_u32(bytes, start + 36)? as usize;
    let time_size = if is_64 { 8 } else { 4 };

    let times_off = start + 44;
    let type_idx_off = times_off + timecnt * time_size;
    let ttinfo_off = type_idx_off + timecnt;

    let mut type_offsets = Vec::with_capacity(typecnt);
    for i in 0..typecnt {
        let utoff = read_be_i32(bytes, ttinfo_off + i * 6)?;
        type_offsets.push(utoff);
    }
    let default_offset = type_offsets[0];
    let mut transitions = Vec::with_capacity(timecnt);
    for i in 0..timecnt {
        let utc_seconds = if is_64 {
            read_be_i64(bytes, times_off + i * 8)?
        } else {
            i64::from(read_be_i32(bytes, times_off + i * 4)?)
        };
        let tidx = usize::from(*bytes.get(type_idx_off + i).ok_or("Truncated TZif type index.")?);
        let offset_seconds = *type_offsets.get(tidx).ok_or("TZif type index out of range.")?;
        transitions.push(TzTransition {
            utc_seconds,
            offset_seconds,
        });
    }
    Ok((transitions, default_offset, start + block_len))
}

/// Parse a POSIX TZ string (e.g. `"EST5EDT,M3.2.0,M11.1.0"`, `"AEST-10AEDT,M10.1.0,M4.1.0/3"`,
/// `"UTC0"`, `"<+0530>-5:30"`).
fn parse_posix_tz(s: &str) -> Option<PosixTz> {
    let mut parts = s.split(',');
    let head = parts.next()?;
    let mut rest = strip_tz_name(head)?;
    let (std_posix_secs, after_std) = parse_posix_offset(rest)?;
    // POSIX sign is inverted relative to ISO/UTC (POSIX "EST5" means UTC-5).
    let std_offset_seconds = -std_posix_secs;
    rest = after_std;
    if rest.is_empty() {
        return Some(PosixTz {
            std_offset_seconds,
            dst_offset_seconds: None,
            dst_start: None,
            dst_end: None,
        });
    }
    let after_dst_name = strip_tz_name(rest)?;
    let dst_offset_seconds = if after_dst_name.is_empty() {
        std_offset_seconds + SECONDS_PER_HOUR as i32
    } else {
        let (dst_posix_secs, leftover) = parse_posix_offset(after_dst_name)?;
        if !leftover.is_empty() {
            return None;
        }
        -dst_posix_secs
    };
    let dst_start = Some(parse_posix_rule(parts.next()?)?);
    let dst_end = Some(parse_posix_rule(parts.next()?)?);
    if parts.next().is_some() {
        return None;
    }
    Some(PosixTz {
        std_offset_seconds,
        dst_offset_seconds: Some(dst_offset_seconds),
        dst_start,
        dst_end,
    })
}

fn strip_tz_name(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix('<') {
        let end = rest.find('>')?;
        Some(&rest[end + 1..])
    } else {
        let idx = s.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(s.len());
        (idx >= 3).then_some(&s[idx..])
    }
}

fn parse_posix_offset(s: &str) -> Option<(i32, &str)> {
    let (sign, mut rest) = if let Some(r) = s.strip_prefix('-') {
        (-1i32, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1i32, r)
    } else {
        (1i32, s)
    };
    let (hh, r) = take_digits(rest)?;
    rest = r;
    let mut mm = 0i32;
    let mut ss = 0i32;
    if let Some(r) = rest.strip_prefix(':') {
        let (m, r2) = take_digits(r)?;
        mm = m;
        rest = r2;
        if let Some(r3) = rest.strip_prefix(':') {
            let (sec, r4) = take_digits(r3)?;
            ss = sec;
            rest = r4;
        }
    }
    Some((sign * (hh * 3600 + mm * 60 + ss), rest))
}

fn parse_posix_rule(s: &str) -> Option<PosixRule> {
    let (date_part, time_part) = match s.split_once('/') {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    let time_seconds = match time_part {
        Some(t) => {
            let (secs, leftover) = parse_posix_offset(t)?;
            if !leftover.is_empty() {
                return None;
            }
            secs
        }
        None => 2 * SECONDS_PER_HOUR as i32,
    };
    if let Some(body) = date_part.strip_prefix('M') {
        let mut nums = body.split('.');
        let month: u8 = nums.next()?.parse().ok()?;
        let week: u8 = nums.next()?.parse().ok()?;
        let weekday: u8 = nums.next()?.parse().ok()?;
        if nums.next().is_some() || !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
            return None;
        }
        return Some(PosixRule::MonthWeekDay {
            month,
            week,
            weekday,
            time_seconds,
        });
    }
    if let Some(body) = date_part.strip_prefix('J') {
        let day: u16 = body.parse().ok()?;
        if !(1..=365).contains(&day) {
            return None;
        }
        return Some(PosixRule::Julian1 { day, time_seconds });
    }
    let day: u16 = date_part.parse().ok()?;
    if day > 365 {
        return None;
    }
    Some(PosixRule::ZeroBasedDay { day, time_seconds })
}

fn take_digits(s: &str) -> Option<(i32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let val: i32 = s[..end].parse().ok()?;
    Some((val, &s[end..]))
}

// ---------------------------------------------------------------------------
// Cron field parser & calendar math (Howard Hinnant proleptic Gregorian)
// ---------------------------------------------------------------------------

const MONTH_NAMES: &[(&str, u8)] = &[
    ("jan", 1),
    ("feb", 2),
    ("mar", 3),
    ("apr", 4),
    ("may", 5),
    ("jun", 6),
    ("jul", 7),
    ("aug", 8),
    ("sep", 9),
    ("oct", 10),
    ("nov", 11),
    ("dec", 12),
];

const DOW_NAMES: &[(&str, u8)] = &[
    ("sun", 0),
    ("mon", 1),
    ("tue", 2),
    ("wed", 3),
    ("thu", 4),
    ("fri", 5),
    ("sat", 6),
];

fn parse_field(
    field: &str,
    min: u8,
    max: u8,
    names: &[(&str, u8)],
    wrap_seven_to_zero: bool,
) -> Result<(u64, bool), &'static str> {
    // Vixie cron treats `*` and `*/step` as wildcarded for DOM/DOW combination semantics.
    let is_wildcard = field == "*" || field.starts_with("*/");
    let mut mask = 0u64;
    for part in field.split(',') {
        if part.is_empty() {
            return Err("Empty segment in cron field.");
        }
        let (range_str, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s: u8 = rhs.parse().map_err(|_| "Invalid cron step value.")?;
                if s == 0 {
                    return Err("Cron step must be >= 1.");
                }
                (lhs, s)
            }
            None => (part, 1),
        };
        let (start, end) = if range_str == "*" {
            (min, if wrap_seven_to_zero { 6 } else { max })
        } else if let Some((a, b)) = range_str.split_once('-') {
            let start = parse_atom(a, min, max, names)?;
            let end = parse_atom(b, min, max, names)?;
            if start > end {
                return Err("Cron range start exceeds end.");
            }
            (start, end)
        } else {
            let v = parse_atom(range_str, min, max, names)?;
            if part.contains('/') {
                (v, if wrap_seven_to_zero { 6 } else { max })
            } else {
                (v, v)
            }
        };
        let mut cur = start;
        while cur <= end {
            let bit = if wrap_seven_to_zero && cur == 7 { 0 } else { cur };
            mask |= 1u64 << bit;
            match cur.checked_add(step) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    if mask == 0 {
        return Err("Cron field matched no values.");
    }
    Ok((mask, is_wildcard))
}

fn parse_atom(token: &str, min: u8, max: u8, names: &[(&str, u8)]) -> Result<u8, &'static str> {
    let lower = token.to_ascii_lowercase();
    if let Some((_, v)) = names.iter().find(|(name, _)| *name == lower) {
        return Ok(*v);
    }
    let val: u8 = token.parse().map_err(|_| "Invalid cron field token.")?;
    if val < min || val > max {
        return Err("Cron field value out of range.");
    }
    Ok(val)
}

fn next_set_bit(mask: u64, from: u8, max: u8) -> Option<u8> {
    (from..=max).find(|&b| (mask & (1u64 << b)) != 0)
}

fn format_offset(minutes: i16) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    format!("{sign}{:02}:{:02}", abs / 60, abs % 60)
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn max_days_in_month(month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 29,
        _ => 0,
    }
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil `(year, month 1..=12, day 1..=31)` from days since 1970-01-01.
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u8, d as u8)
}

fn unix_secs_from_civil(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> i64 {
    days_from_civil(year, month, day) * SECONDS_PER_DAY
        + i64::from(hour) * SECONDS_PER_HOUR
        + i64::from(minute) * SECONDS_PER_MINUTE
}

/// Render the scheduled instant using the offset in effect at that instant.
pub fn occurrence_time(ms: u64, offset_seconds: i32) -> String {
    let seconds = (ms / 1000) as i64;
    let render = |s: i64| {
        let (year, month, day, hour, minute) = civil_from_unix_secs(s);
        let second = s.rem_euclid(60);
        let millis = ms % 1000;
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}")
    };
    let utc = render(seconds);
    if offset_seconds == 0 {
        return format!("{utc} UTC");
    }
    let local = render(seconds + i64::from(offset_seconds));
    let offset = format_offset((offset_seconds / 60) as i16);
    format!("{local} {offset} ({utc} UTC)")
}

fn civil_from_unix_secs(secs: i64) -> (i32, u8, u8, u8, u8) {
    let days = secs.div_euclid(SECONDS_PER_DAY);
    let rem = secs.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hour = (rem / SECONDS_PER_HOUR) as u8;
    let minute = ((rem % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE) as u8;
    (year, month, day, hour, minute)
}

/// Day of week: 0 = Sunday .. 6 = Saturday (1970-01-01 was Thursday = 4).
fn weekday_of(year: i32, month: u8, day: u8) -> u8 {
    (days_from_civil(year, month, day) + 4).rem_euclid(7) as u8
}

fn nth_weekday_of_month(year: i32, month: u8, week: u8, weekday: u8) -> u8 {
    let first_wd = weekday_of(year, month, 1);
    let delta = (weekday + 7 - first_wd) % 7;
    let mut day = 1 + delta + (week - 1) * 7;
    let dim = days_in_month(year, month);
    while day > dim {
        day -= 7;
    }
    day
}

fn advance_minute(year: &mut i32, month: &mut u8, day: &mut u8, hour: &mut u8, minute: &mut u8) {
    *minute += 1;
    if *minute >= 60 {
        *minute = 0;
        *hour += 1;
        if *hour >= 24 {
            *hour = 0;
            *day += 1;
            if *day > days_in_month(*year, *month) {
                *day = 1;
                *month += 1;
                if *month > 12 {
                    *month = 1;
                    *year += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> u64 {
        (unix_secs_from_civil(year, month, day, hour, minute) as u64) * 1_000
    }

    #[test]
    fn parses_standard_cron_aliases_names_and_rejects_impossible_dates() {
        let expr = CronExpr::parse("0 9 * * mon-fri").unwrap();
        // 2026-12-12 is Saturday -> next weekday 09:00 UTC is Monday 2026-12-14 09:00 UTC.
        let sat = utc_ms(2026, 12, 12, 10, 0);
        assert_eq!(expr.next_after(&Timezone::Utc, sat), Some(utc_ms(2026, 12, 14, 9, 0)));

        let daily = CronExpr::parse("@daily").unwrap();
        assert_eq!(daily.next_after(&Timezone::Utc, sat), Some(utc_ms(2026, 12, 13, 0, 0)));

        // Leap day 2028-02-29.
        let leap = CronExpr::parse("30 12 29 feb *").unwrap();
        assert_eq!(leap.next_after(&Timezone::Utc, sat), Some(utc_ms(2028, 2, 29, 12, 30)));

        // Stepped wildcard `*/1` keeps Vixie wildcard semantics (matches Mondays only, not every day).
        let mon_step = CronExpr::parse("0 0 */1 * mon").unwrap();
        assert_eq!(
            mon_step.next_after(&Timezone::Utc, sat),
            Some(utc_ms(2026, 12, 14, 0, 0))
        );

        // POSIX Julian footer rules (both 1-based Jn and 0-based n) compute DST offsets accurately.
        let julian = parse_posix_tz("EST5EDT,J60/2,J300/2").unwrap();
        let zero_based = parse_posix_tz("EST5EDT,59/2,299/2").unwrap();
        let jul_utc = unix_secs_from_civil(2026, 7, 1, 12, 0);
        let jan_utc = unix_secs_from_civil(2026, 1, 15, 12, 0);
        assert_eq!(julian.offset_at(jul_utc), -4 * 3600);
        assert_eq!(julian.offset_at(jan_utc), -5 * 3600);
        assert_eq!(zero_based.offset_at(jul_utc), -4 * 3600);
        assert_eq!(zero_based.offset_at(jan_utc), -5 * 3600);

        // Impossible dates rejected.
        assert!(CronExpr::parse("0 0 31 2 *").is_err());
        assert!(CronExpr::parse("0 0 31 4 *").is_err());
        assert!(CronExpr::parse("60 * * * *").is_err());
        assert!(CronExpr::parse("*/0 * * * *").is_err());
    }

    #[test]
    fn dst_spring_forward_gap_is_skipped_and_fall_back_repeat_fires_once() {
        // Synthetic America/New_York-like TZif using POSIX rule EST5EDT,M3.2.0,M11.1.0:
        // 2026 spring forward: Sun 2026-03-08 02:00 EST (07:00 UTC) -> 03:00 EDT.
        // 2026 fall back:      Sun 2026-11-01 02:00 EDT (06:00 UTC) -> 01:00 EST.
        let ny = Timezone::Tzif {
            name: "America/New_York".into(),
            transitions: vec![],
            default_offset_seconds: -5 * 3600,
            posix_tail: parse_posix_tz("EST5EDT,M3.2.0,M11.1.0"),
        };

        // 02:30 local does not exist on 2026-03-08 -> skipped to 2026-03-09 02:30 EDT (06:30 UTC).
        let gap_cron = CronExpr::parse("30 2 * * *").unwrap();
        let before_gap = utc_ms(2026, 3, 8, 6, 0); // 01:00 EST
        assert_eq!(gap_cron.next_after(&ny, before_gap), Some(utc_ms(2026, 3, 9, 6, 30)));

        // 01:30 local occurs twice on 2026-11-01: 05:30 UTC (EDT) and 06:30 UTC (EST).
        // Must fire ONCE on the FIRST occurrence (05:30 UTC), then next day 2026-11-02 01:30 EST (06:30 UTC).
        let repeat_cron = CronExpr::parse("30 1 * * *").unwrap();
        let before_repeat = utc_ms(2026, 11, 1, 4, 0); // 00:00 EDT
        let runs = repeat_cron.next_runs(&ny, before_repeat, 2);
        assert_eq!(runs, vec![utc_ms(2026, 11, 1, 5, 30), utc_ms(2026, 11, 2, 6, 30)]);
    }

    #[test]
    fn latest_due_in_coalesces_missed_occurrences() {
        let every_15 = CronExpr::parse("*/15 * * * *").unwrap();
        let due = utc_ms(2026, 12, 12, 10, 0);
        let now = utc_ms(2026, 12, 12, 10, 50);
        // Occurrences in [10:00, 10:50]: 10:00, 10:15, 10:30, 10:45 -> latest is 10:45 with earlier coalesced.
        assert_eq!(
            every_15.latest_due_in(&Timezone::Utc, due, now),
            (Some(utc_ms(2026, 12, 12, 10, 45)), true)
        );
    }
}
