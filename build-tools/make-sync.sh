#!/usr/bin/env bash
set -euo pipefail

# macOS (BSD) sed requires an empty-string argument after -i; GNU sed does not
if sed --version 2>/dev/null | grep -q GNU; then
    SI=(sed -i)
else
    SI=(sed -i '')
fi

replace_rs() {
    local expression="$1"
    shift
    if [ "$#" -eq 0 ]; then
        set -- src tests examples
    fi
    find "$@" -type f -name '*.rs' -exec "${SI[@]}" "$expression" {} +
}

rm -rf sea-orm-sync/src sea-orm-sync/tests
cp -r src tests sea-orm-sync
cp examples/quickstart/src/main.rs sea-orm-sync/examples/quickstart/src/main.rs
rm -rf sea-orm-sync/src/bin
cd sea-orm-sync

# Rustfmt resolves this gated module, so replace its async-only tests with an empty file.
printf '%s\n' '// Async-only metric tests are omitted from the sync crate.' > src/database/stream/metric/tests.rs

# Omit hidden async-only associated methods and async row collection internals.
replace_rs '
/^    #\[cfg(not(feature = "sync"))\]$/ {
    N
    /\n    #\[doc(hidden)\]$/b async_rows
    /\n    fn query_stream_raw(/b async_rows
    /\n    fn query_stream</b async_rows
    /\n    pub(super) fn rows_from_statement(/b async_rows
    /\n    pub(super) fn row_stream(/b async_rows
    /\n    pub(crate) fn query_stream(/b async_rows
    b
}
/^    #\[cfg(all($/ {
    :span_cfg
    N
    /\n    ))\]$/!b span_cfg
    N
    /\n    fn query_all_span(/!b
    b async_rows
}
b
:async_rows
N
/\n    }$/!b async_rows
d
' src

replace_rs '
/^$/ {
    N
    /^\n#\[doc(hidden)\]$/!b
    N
    /\n#\[cfg(not(feature = "sync"))\]$/!b
    N
    /\npub mod [[:alnum:]_][[:alnum:]_]* {$/!b
    :async_hidden_module
    N
    /\n}$/!b async_hidden_module
    N
    /\n$/! {
        s/.*\n//
        b
    }
    d
}
' src/lib.rs

replace_rs '
/^#\[cfg(.*not(feature = "sync").*)\]$/ {
    N
    /\nuse futures_util::stream::BoxStream;$/d
    /\npub(crate) fn trace_rows</!b
    :row_helper
    N
    /\n}$/!b row_helper
    d
}
' src/database/connection.rs src/database/db_connection.rs src/database/executor.rs src/database/transaction.rs \
    src/driver/sqlx_mysql.rs src/driver/sqlx_postgres.rs src/driver/sqlx_sqlite.rs

# Async syntax.
replace_rs '
/Box::pin(/ {
    :pinned_call
    /)[[:space:]]*\.await/! {
        N
        b pinned_call
    }
    s/Box::pin(\(.*\))[[:space:]]*\.await/\1/
}
' src/schema/builder.rs

replace_rs '
s/\.left_future()//g
s/\.right_future()//g
s/TryFutureExt::map_ok(/Result::map(/g

s/^\([[:space:]]*\)async \(move \)\{0,1\}{ \([^{;}]*\) }$/\1\3/
s/Box::pin(async move {/({/
s/async move {/{/

s/async fn /fn /g
s/async |/|/g
s/async {/{/g
s/\.await//g

/#\[async_trait::async_trait/d
s/transaction_with_config_async/transaction_with_config/g
s/transaction_async/transaction/g

s/#\[macro_rules_attribute::apply(smol_macros::test!)\]/#[test]/
/#\[macro_rules_attribute::apply(smol_macros::main!)\]/d
s/#\[tokio::test\]/#[test]/
/#\[tokio::main\]/d
'

# Convert async return types and callbacks.
replace_rs '
s/impl Future<Output = \(.*\)> {$/\1 {/
s/impl Future<Output = \(.*\)>$/\1/
s/AsyncFnOnce/FnOnce/g
'
replace_rs "
s/Pin<Box<dyn Future<Output = Result<Self::Stream<'a>, DbErr>> + 'a + Send>>/Result<Self::Stream<'a>, DbErr>/
s/Pin<Box<dyn Future<Output = Result<T, E>> + Send + '[bc]>>/Result<T, E>/
s/\([>:] \)BoxFuture<'[[:alnum:]_]*, \(Result<[^<>]*<[^<>]*>[^<>]*>\)>/\1\2/g
s/\([>:] \)BoxFuture<'[[:alnum:]_]*, \(Result<[^<>]*>\)>/\1\2/g
"

# Remove the async_trait lifetime bounds from builder methods converted to Result.
replace_rs "
/^    fn .*<'conn, 'query, 'task, S>(\$/ {
    :builder_signature
    N
    /\n    {\$/!b builder_signature
    / -> Result</!b
    s/<'conn, 'query, 'task, S>/<S: StatementBuilder>/
    s/(\n        &'conn self,\n        stmt: &'query S,\n    )/(\&self, stmt: \&S)/
    s/\n    where\n        'conn: 'task,\n        'query: 'task,\n        S: StatementBuilder + 'task,\n        Self: 'task,\n    {/ {/
}
" src

if grep -RnE '(^|[^[:alnum:]_:])BoxFuture([[:space:]]*<|[[:space:]]*$)' src tests examples; then
    echo 'Unsupported internal BoxFuture form' >&2
    exit 1
else
    status=$?
    if [ "$status" -ne 1 ]; then
        exit "$status"
    fi
fi

replace_rs "
s/: Send + Sync {/ {/
s/: Send {/ {/
s/>: Send$/>/
s/: Sync {/ {/
s/ + Sync//
s/ + Send//
s/Send + //
s/Arc<dyn std::error::Error>/Arc<dyn std::error::Error + Send + Sync>/
/T: Send,/d
/R::Model: Send,/d
/S::Item: Send,/d
" src

# Stream syntax and async imports.
replace_rs "
s/futures_util::stream::once({/std::iter::once({/
s/type Stream<'a>: Stream/type Stream<'a>: Iterator/
s/Box::pin/Box::new/
s/S: Stream</S: Iterator</
s/use futures_util::lock::Mutex;/use std::sync::Mutex;/
s/use futures_util::lock::MutexGuard;/use std::sync::MutexGuard;/
s/, pin::Pin//
s/{pin::Pin, /{/
s/{task::Poll, /{/
s/{future::Future, /{/
s/, task::Poll//
/use std::{task::Poll};/d
/use std::{future::Future};/d
/use std::future::Future;/d
s/, future::Future//
"

# Remove the cfg with its async import so it does not gate the next item.
replace_rs '
/^[[:space:]]*#\[cfg(/ {
    :import_cfg
    /\]$/! {
        N
        b import_cfg
    }
    N
    /\n[[:space:]]*use futures_util::Stream\(Ext\)\{0,1\};$/d
    /\n[[:space:]]*use futures_util::\(Try\)\{0,1\}FutureExt;$/d
    P
    D
}
/^[[:space:]]*use futures_util::\(Try\)\{0,1\}FutureExt;$/d
/^[[:space:]]*use futures_util::future::ready;$/d
/^[[:space:]]*use futures_util::future::{OptionFuture, ready};$/d
/^[[:space:]]*use futures_util::{FutureExt, TryFutureExt};$/d
/^[[:space:]]*use futures_util::stream::{self, BoxStream};$/d
/^[[:space:]]*use std::task::{Context, Poll};$/d
'

replace_rs '
/use futures_util::Stream/d
/use futures_util::{TryStreamExt,/d
/use async_stream::/d
/\/\/\/ use futures_util::TryStreamExt;/d
'
replace_rs '
/^#\[cfg(not(feature = "sync"))\]$/{N;/use .*BoxFuture;/d;}
/^pub(crate) use futures_util::future::BoxFuture;$/d
/^use super::BoxFuture;$/d
s/{BoxFuture, /{/
s/, database::BoxFuture//
'

cargo +nightly fmt
