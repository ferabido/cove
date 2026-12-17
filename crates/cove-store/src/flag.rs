//! `Flag`: a Rust `bool` as the schema stores it.
//!
//! The schema keeps flags as `INTEGER`/`BIGINT` 0 and 1 (docs/dev/database.md). SQLite's driver coerces
//! between `bool` and integers, PostgreSQL's does not, and PostgreSQL returns a real `BOOLEAN` from
//! expressions such as `EXISTS (...)`. `Flag` decodes both and encodes the integer, so row structs write
//! `#[sqlx(try_from = "Flag")] field: bool` and binds use [`flag`] (docs/dev/postgres.md).

use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::{Database, Decode, Encode, Type, ValueRef};

/// A flag column: `0`/`1` in integer columns, `BOOLEAN` in expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Flag(pub bool);

/// A nullable flag column (see [`Flag`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OptFlag(pub Option<bool>);

/// The value to bind for a flag: an integer, which both databases accept in an integer column.
#[must_use]
pub fn flag(value: impl std::borrow::Borrow<bool>) -> i64 {
    i64::from(*value.borrow())
}

impl From<Flag> for bool {
    fn from(flag: Flag) -> Self {
        flag.0
    }
}

impl From<OptFlag> for Option<bool> {
    fn from(flag: OptFlag) -> Self {
        flag.0
    }
}

impl<DB: Database> Type<DB> for Flag
where
    i64: Type<DB>,
    bool: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <i64 as Type<DB>>::compatible(ty) || <bool as Type<DB>>::compatible(ty)
    }
}

impl<'q, DB: Database> Encode<'q, DB> for Flag
where
    i64: Encode<'q, DB>,
{
    fn encode_by_ref(&self, buf: &mut <DB as Database>::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <i64 as Encode<'q, DB>>::encode_by_ref(&i64::from(self.0), buf)
    }
}

impl<'r, DB: Database> Decode<'r, DB> for Flag
where
    i64: Decode<'r, DB> + Type<DB>,
    bool: Decode<'r, DB> + Type<DB>,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        let integer = <i64 as Type<DB>>::compatible(&value.type_info());
        if integer {
            <i64 as Decode<'r, DB>>::decode(value).map(|n| Self(n != 0))
        } else {
            <bool as Decode<'r, DB>>::decode(value).map(Self)
        }
    }
}

impl<DB: Database> Type<DB> for OptFlag
where
    i64: Type<DB>,
    bool: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <i64 as Type<DB>>::compatible(ty) || <bool as Type<DB>>::compatible(ty)
    }
}

impl<'r, DB: Database> Decode<'r, DB> for OptFlag
where
    i64: Decode<'r, DB> + Type<DB>,
    bool: Decode<'r, DB> + Type<DB>,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        if value.is_null() {
            return Ok(Self(None));
        }
        Flag::decode(value).map(|f| Self(Some(f.0)))
    }
}
