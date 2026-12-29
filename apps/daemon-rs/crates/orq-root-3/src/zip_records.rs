//! Port of apps/daemon/src/zip-records.ts
//!
//! One entry's records in a `.zip`, for the in-memory writer (`session_profiles/files.rs`) and the one on disk
//! (`knowledge/transfer/zip_writer.rs`).
use rt::date::Date;
use rt::zlib::crc32;
use rt::{Error, Result, str16};

/// The DOS date and time every entry carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZipStamp {
    pub time: u16,
    pub date: u16,
}

/// MS-DOS time and date of `when` (local time, 2-second resolution; the format holds the years 1980 to 2107).
pub fn dos_date_time(when: &Date) -> ZipStamp {
    let year = when.get_full_year().clamp(1980, 2107);
    ZipStamp {
        time: ((when.get_hours() << 11) | (when.get_minutes() << 5) | (when.get_seconds() >> 1)) as u16,
        date: (((year - 1980) << 9) | ((when.get_month() + 1) << 5) | when.get_date()) as u16,
    }
}

fn out_of_range(value: usize, max: u32) -> Error {
    let message = format!("The value of \"value\" is out of range. It must be >= 0 and <= {max}. Received {value}");
    Error::node("RangeError", "ERR_OUT_OF_RANGE", message)
}
pub(crate) fn u16_le(value: usize) -> rt::Result<[u8; 2]> {
    u16::try_from(value).map(u16::to_le_bytes).map_err(|_| out_of_range(value, u16::MAX.into()))
}
pub(crate) fn u32_le(value: usize) -> rt::Result<[u8; 4]> {
    u32::try_from(value).map(u32::to_le_bytes).map_err(|_| out_of_range(value, u32::MAX))
}

/// What [`zip_entry_records`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZipEntryRecords {
    /// Header, name, body.
    pub record: Vec<u8>,
    /// Central directory header, name.
    pub central: Vec<u8>,
}

/// One entry's records: the local one (header, name, body) written at `offset`, and the central directory one (header, name). `deflated`:
/// `data` deflated (stored instead when not smaller). A regular file with the permission bits of `mode`.
pub fn zip_entry_records(name: &str, data: &[u8], deflated: &[u8], offset: i64, stamp: ZipStamp, mode: i64) -> Result<ZipEntryRecords> {
    let Ok(name_length) = u16::try_from(name.len()) else {
        return Err(Error::new(format!("\"{}…\" is too long a name for a zip.", str16::slice(name, 0, 80))));
    };
    let stored = deflated.len() >= data.len();
    let body = if stored { data } else { deflated };
    let method = if stored { 0 } else { 8 };
    let version = 20_u16.to_le_bytes();

    // What both headers hold alike, from the flags (UTF-8 names) to the name's length.
    let mut shared = Vec::with_capacity(22);
    for field in [0x0800, method, stamp.time, stamp.date] {
        shared.extend(field.to_le_bytes());
    }
    for field in [crc32(data).to_le_bytes(), u32_le(body.len())?, u32_le(data.len())?] {
        shared.extend(field);
    }
    shared.extend(name_length.to_le_bytes());

    let mut record = Vec::with_capacity(30 + name.len() + body.len());
    record.extend(0x0403_4b50_u32.to_le_bytes());
    record.extend(version);
    record.extend_from_slice(&shared);
    record.extend([0; 2]); // no extra field
    record.extend_from_slice(name.as_bytes());
    record.extend_from_slice(body);

    let mut central = Vec::with_capacity(46 + name.len());
    central.extend(0x0201_4b50_u32.to_le_bytes());
    central.extend([20, 3]); // made by unix
    central.extend(version);
    central.extend_from_slice(&shared);
    central.extend([0; 8]); // no extra field, comment, disk or internal attributes
    central.extend((((0o100_000 | (mode & 0o777)) as u32) << 16).to_le_bytes()); // a regular file
    central.extend(u32_le(offset as usize)?);
    central.extend_from_slice(name.as_bytes());
    Ok(ZipEntryRecords { record, central })
}
