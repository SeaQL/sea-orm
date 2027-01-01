use super::impl_timestamp;
use crate as sea_orm;
use crate::{DbErr, TryGetError, prelude::Jiff1Timestamp};
use std::ops::{Deref, DerefMut};

// AI-generated:
/// A jiff 1.x timestamp mapped to i64 in database
#[derive(derive_more::Debug, Copy, Clone, PartialEq, Eq, Hash)]
#[debug("{_0:?}")]
pub struct Jiff1UnixTimestamp(pub Jiff1Timestamp);

// AI-generated:
/// A jiff 1.x timestamp mapped to i64 in database, but in milliseconds
#[derive(derive_more::Debug, Copy, Clone, PartialEq, Eq, Hash)]
#[debug("{_0:?}")]
pub struct Jiff1UnixTimestampMillis(pub Jiff1Timestamp);

impl_timestamp!(
    Jiff1UnixTimestamp,
    Jiff1Timestamp,
    from_timestamp,
    to_timestamp
);

impl_timestamp!(
    Jiff1UnixTimestampMillis,
    Jiff1Timestamp,
    from_timestamp_millis,
    to_timestamp_millis
);

fn from_timestamp(ts: i64) -> Option<Jiff1UnixTimestamp> {
    Jiff1Timestamp::from_second(ts).ok().map(Jiff1UnixTimestamp)
}

fn to_timestamp(ts: Jiff1UnixTimestamp) -> i64 {
    ts.0.as_second()
}

fn from_timestamp_millis(ts: i64) -> Option<Jiff1UnixTimestampMillis> {
    Jiff1Timestamp::from_millisecond(ts)
        .ok()
        .map(Jiff1UnixTimestampMillis)
}

fn to_timestamp_millis(ts: Jiff1UnixTimestampMillis) -> i64 {
    ts.0.as_millisecond()
}
