//! Live literal patches for development builds.
//!
//! The `hot-reload` feature makes a composable read its literals through a
//! runtime registry. A host can change a registered literal over a loopback
//! connection, and the subscribed compositions recompose on the next frame.
//! No Cargo rebuild or process restart is involved.
//!
//! This is a small hook for values, not a function-body patcher. Adding functions,
//! types or signatures still needs a rebuild. The IntelliJ runner keeps using
//! its own function-body patcher for that.

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
use std::{
    io::{BufRead, BufReader},
    net::TcpStream,
};

#[cfg(not(target_arch = "wasm32"))]
use cranpose_core::runtime::UiDispatcher;
use cranpose_core::{
    MutableState, collections::map::HashMap as FastHashMap, composer_context, mutableStateOf,
};

/// The environment variable naming the patch host's loopback `address:port`.
pub const ADDRESS_VARIABLE: &str = "CRANPOSE_HOT_PATCH_ADDRESS";

/// A value that a live patch can carry.
///
/// Implementations parse the text a host sends and fall back to the
/// compile-time literal when the text is not a valid value of their type.
pub trait HotLiteral: Sized + 'static {
    /// Parses a patch value, returning `None` for text of the wrong shape.
    fn from_patch_text(text: &str) -> Option<Self>;

    /// Renders the compile-time value as the wire text of a patch.
    fn to_patch_text(&self) -> String;
}

impl HotLiteral for &'static str {
    fn from_patch_text(text: &str) -> Option<Self> {
        Some(Box::leak(text.to_owned().into_boxed_str()))
    }

    fn to_patch_text(&self) -> String {
        (*self).to_owned()
    }
}

impl HotLiteral for bool {
    fn from_patch_text(text: &str) -> Option<Self> {
        match text {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn to_patch_text(&self) -> String {
        self.to_string()
    }
}

impl HotLiteral for char {
    fn from_patch_text(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        let first = chars.next()?;
        (chars.next().is_none()).then_some(first)
    }

    fn to_patch_text(&self) -> String {
        self.to_string()
    }
}

macro_rules! number_literal {
    ($($ty:ty),+ $(,)?) => {$(
        impl HotLiteral for $ty {
            fn from_patch_text(text: &str) -> Option<Self> {
                text.parse().ok()
            }

            fn to_patch_text(&self) -> String {
                self.to_string()
            }
        }
    )+};
}

number_literal!(
    i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);

struct Entry {
    text: String,
    initial: String,
    source: &'static str,
}

type EntryMap = FastHashMap<&'static str, Entry>;

static ENTRIES: LazyLock<Mutex<EntryMap>> = LazyLock::new(|| Mutex::new(EntryMap::default()));
static REVISION: LazyLock<Mutex<Option<MutableState<u64>>>> = LazyLock::new(|| Mutex::new(None));
#[cfg(not(target_arch = "wasm32"))]
static UI_DISPATCHER: LazyLock<Mutex<Option<UiDispatcher>>> = LazyLock::new(|| Mutex::new(None));

fn entries() -> MutexGuard<'static, EntryMap> {
    ENTRIES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registered literal and the text it currently carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiteralInfo {
    /// The source-position key the macro generated.
    pub key: &'static str,
    /// The original source text, used by tools to detect edits.
    pub source: &'static str,
    /// The value now in effect.
    pub text: String,
}

/// Returns the literals registered so far, ordered by key.
pub fn registered() -> Vec<LiteralInfo> {
    let entries = entries();
    let mut found: Vec<_> = entries
        .iter()
        .map(|(key, entry)| LiteralInfo {
            key,
            source: entry.source,
            text: entry.text.clone(),
        })
        .collect();
    found.sort_by(|left, right| left.key.cmp(right.key));
    found
}

/// Reads a literal through the live registry.
///
/// Returns `default` until a host patches the key. During composition the read
/// subscribes the current scope through a shared revision, so a patch
/// recomposes it on the next frame. Outside composition the current text is
/// returned without a subscription.
pub fn literal<T: HotLiteral>(key: &'static str, default: T, source: &'static str) -> T {
    let initial = default.to_patch_text();
    let text = {
        let mut entries = entries();
        entries
            .entry(key)
            .or_insert_with(|| Entry {
                text: initial.clone(),
                initial,
                source,
            })
            .text
            .clone()
    };
    if composer_context::try_with_composer(|_| ()).is_some() {
        let revision = {
            let mut held = REVISION.lock().unwrap_or_else(PoisonError::into_inner);
            if held.is_none_or(|state| !state.is_alive()) {
                *held = Some(mutableStateOf(0));
            }
            held.expect("a revision was just installed")
        };
        revision.get();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = cranpose_core::runtime::current_runtime_handle() {
            *UI_DISPATCHER.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(handle.dispatcher());
        }
    }
    T::from_patch_text(&text).unwrap_or(default)
}

/// Why applying a patch failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatchError {
    /// No composable has registered the key.
    #[error("no literal registered under {0:?}")]
    UnknownKey(String),
}

/// Sets the text of a registered literal.
///
/// The next frame reads the new value. Returns `UnknownKey` when no composable
/// has registered the key; hosts may ignore that result for literals they no
/// longer render.
pub fn apply_patch(key: &str, text: &str) -> Result<(), PatchError> {
    {
        let mut entries = entries();
        let entry = entries
            .get_mut(key)
            .ok_or_else(|| PatchError::UnknownKey(key.to_owned()))?;
        text.clone_into(&mut entry.text);
    }
    let revision = {
        let held = REVISION.lock().unwrap_or_else(PoisonError::into_inner);
        *held
    };
    if let Some(revision) = revision {
        #[cfg(target_arch = "wasm32")]
        bump_revision(revision);
        #[cfg(not(target_arch = "wasm32"))]
        {
            if revision.is_alive() {
                bump_revision(revision);
            } else if let Some(dispatcher) = UI_DISPATCHER
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                dispatcher.post(bump_revision_on_ui);
            }
        }
    }
    Ok(())
}

/// Restores a registered literal to its original source text.
pub fn clear_patch(key: &str) -> Result<(), PatchError> {
    let initial = entries()
        .get(key)
        .map(|entry| entry.initial.clone())
        .ok_or_else(|| PatchError::UnknownKey(key.to_owned()))?;
    apply_patch(key, &initial)
}

/// Connects to the host named by [`ADDRESS_VARIABLE`], if it is set.
///
/// Each line is `key<TAB>text`. The reader runs on its own thread until the
/// connection closes. Without the variable this does nothing.
#[cfg(not(target_arch = "wasm32"))]
pub fn connect_from_env() {
    let Ok(address) = std::env::var(ADDRESS_VARIABLE) else {
        return;
    };
    match TcpStream::connect(&address) {
        Ok(stream) => {
            std::thread::Builder::new()
                .name("cranpose-hot-patch".to_owned())
                .spawn(move || read_patches(stream))
                .expect("spawn the hot patch reader");
        }
        Err(error) => log::warn!("hot patch host at {address} is unreachable: {error}"),
    }
}

fn bump_revision(revision: MutableState<u64>) {
    let next = revision.get_non_reactive().wrapping_add(1);
    revision.set(next);
}

fn bump_revision_on_ui() {
    let revision = {
        let held = REVISION.lock().unwrap_or_else(PoisonError::into_inner);
        *held
    };
    if let Some(revision) = revision
        && revision.is_alive()
    {
        bump_revision(revision);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_patches(stream: TcpStream) {
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let Some((key, text)) = line.split_once('\t') else {
            continue;
        };
        if let Err(error) = apply_patch(key, text) {
            log::debug!("skipped patch for {key}: {error}");
        }
    }
}
