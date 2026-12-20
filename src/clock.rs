//! A board without a backed-up RTC can boot years in the past. A plausible
//! offline clock is usable for reminders even if the kernel has no NTP fix.
use super::*;

const EARLIEST: i64 = 1_704_067_200; // 2024-01-01 UTC

pub fn invalid(now: i64) -> bool {
    now < EARLIEST
}

pub fn wait_at_start() {
    wait_until_valid(db::now, thread::sleep);
}

fn wait_until_valid(mut now: impl FnMut() -> i64, mut sleep: impl FnMut(Duration)) {
    // Bound the wait independently of jumps in the system clock.
    for _ in 0..15 {
        if !invalid(now()) {
            break;
        }
        sleep(Duration::from_secs(1));
    }
}

fn synchronized() -> Option<bool> {
    // SAFETY: timex is a C record. Zero modes only queries the kernel clock.
    let mut info: libc::timex = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::adjtimex(&mut info) };
    (result >= 0).then_some(result != libc::TIME_ERROR && info.status & libc::STA_UNSYNC == 0)
}

pub fn snapshot(d: &db::Store) -> V {
    let now = db::now();
    json!({"local": d.local_time(now).ok(), "synchronized": synchronized()})
}

#[test]
fn startup_wait_is_bounded_and_skips_a_plausible_offline_clock() {
    for (bad_samples, expected) in [(0, 0), (9, 9), (100, 15)] {
        let mut samples = 0;
        let mut waited = Duration::ZERO;
        wait_until_valid(
            || {
                samples += 1;
                if samples <= bad_samples {
                    1_501_923_605
                } else {
                    EARLIEST
                }
            },
            |d| waited += d,
        );
        assert_eq!(waited, Duration::from_secs(expected));
    }
}
