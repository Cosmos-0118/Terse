//! The user's time zone, for showing history and block-log times in local time.

use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

/// `TIME_ZONE_ID_DAYLIGHT`: daylight saving time is in effect.
const DAYLIGHT: u32 = 2;

/// Seconds to add to a UTC Unix time to get local wall-clock time.
pub fn local_offset_secs() -> i64 {
    let mut tz = TIME_ZONE_INFORMATION::default();
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    let bias = tz.Bias + if id == DAYLIGHT { tz.DaylightBias } else { 0 };
    -i64::from(bias) * 60
}
