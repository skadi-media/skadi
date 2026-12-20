//! Library lists kept across navigation (SKADI-T-0808).
//!
//! The films, TV and audiobooks pages used to load their whole list on every
//! visit, so going away and back showed a full load each time. This store
//! keeps the last list each page received, for the whole app, so a page that
//! mounts again renders it at once; the page then revalidates it with the
//! list's `ETag` and the server answers `304` when nothing changed.
//!
//! In memory only: a full reload starts empty. Each list remembers whose it
//! is ([`api::session_key`]), and signing in or out clears the store, so one
//! member's list is never shown to another.
//!
//! A thread-local, not a signal: the wasm UI is single-threaded, and the
//! store must outlive every page's reactive scope.

use std::cell::RefCell;
use std::thread::LocalKey;

use serde::de::DeserializeOwned;

use crate::api::{self, API_BASE, ApiError, Book, Conditional, Movie, Series};

/// One kept list: whose it is, its `ETag`, and the items.
struct Slot<T> {
    owner: String,
    etag: Option<String>,
    items: Vec<T>,
}

type Kept<T> = RefCell<Option<Slot<T>>>;

thread_local! {
    static MOVIES: Kept<Movie> = const { RefCell::new(None) };
    static SERIES: Kept<Series> = const { RefCell::new(None) };
    static BOOKS: Kept<Book> = const { RefCell::new(None) };
}

/// Drop every kept list (sign-in, sign-out).
pub fn clear() {
    MOVIES.with(|s| *s.borrow_mut() = None);
    SERIES.with(|s| *s.borrow_mut() = None);
    BOOKS.with(|s| *s.borrow_mut() = None);
}

/// The kept list, if there is one for the session signed in now.
fn kept<T: Clone>(key: &'static LocalKey<Kept<T>>) -> Option<Vec<T>> {
    let me = api::session_key();
    key.with(|s| {
        s.borrow()
            .as_ref()
            .filter(|slot| slot.owner == me)
            .map(|slot| slot.items.clone())
    })
}

/// Keep `items` with `etag` for `owner`, unless the session changed while
/// the request was in flight.
fn keep<T>(key: &'static LocalKey<Kept<T>>, owner: String, etag: Option<String>, items: Vec<T>) {
    if api::session_key() != owner {
        return;
    }
    key.with(|s| {
        *s.borrow_mut() = Some(Slot { owner, etag, items });
    });
}

/// The `ETag` of the kept list, if there is one for this session.
fn kept_etag<T>(key: &'static LocalKey<Kept<T>>, owner: &str) -> Option<String> {
    key.with(|s| {
        s.borrow()
            .as_ref()
            .filter(|slot| slot.owner == owner)
            .and_then(|slot| slot.etag.clone())
    })
}

/// Fetch `url`, conditionally when a list is kept. `Ok(None)`: the kept list
/// is current (`304`), leave the page as it is. `Ok(Some(items))`: a new list,
/// now kept.
async fn refresh<T: Clone + DeserializeOwned>(
    key: &'static LocalKey<Kept<T>>,
    url: &str,
    what: &str,
) -> Result<Option<Vec<T>>, ApiError> {
    let owner = api::session_key();
    let etag = kept_etag(key, &owner);
    match api::get_conditional::<Vec<T>>(url, what, etag.as_deref()).await? {
        Conditional::NotModified => Ok(None),
        Conditional::Fresh { value, etag } => {
            keep(key, owner, etag, value.clone());
            Ok(Some(value))
        }
    }
}

/// The films list kept from the last visit.
#[must_use]
pub fn movies() -> Option<Vec<Movie>> {
    kept(&MOVIES)
}

/// Revalidate the films list (see [`refresh`]).
pub async fn refresh_movies() -> Result<Option<Vec<Movie>>, ApiError> {
    refresh(&MOVIES, &format!("{API_BASE}/movies"), "list movies").await
}

/// The series list kept from the last visit.
#[must_use]
pub fn series() -> Option<Vec<Series>> {
    kept(&SERIES)
}

/// Revalidate the series list (see [`refresh`]).
pub async fn refresh_series() -> Result<Option<Vec<Series>>, ApiError> {
    refresh(&SERIES, &api::series_list_url(), "list series").await
}

/// The audiobooks list kept from the last visit.
#[must_use]
pub fn books() -> Option<Vec<Book>> {
    kept(&BOOKS)
}

/// Revalidate the audiobooks list (see [`refresh`]).
pub async fn refresh_books() -> Result<Option<Vec<Book>>, ApiError> {
    refresh(&BOOKS, &format!("{API_BASE}/books"), "list books").await
}

/// Test seam: keep `items` for the session signed in now, as a `200` would.
#[doc(hidden)]
pub fn keep_movies_for_test(etag: Option<String>, items: Vec<Movie>) {
    keep(&MOVIES, api::session_key(), etag, items);
}
