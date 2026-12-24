//! Desktop adapters for score edits shared by the UI and other hosts.

use super::{
    clip_reply::EditReply,
    shared::{DocumentBase, ProjectSnapshot},
};
use crate::state::AppStateInner;

/// The point updates have already published their changes. A close confirms
/// that exact revision, so a client missing a point must request recovery.
pub(super) fn parameter_gesture_close(inner: &AppStateInner) -> EditReply {
    EditReply::published(DocumentBase::capture(inner), None, inner)
}

#[derive(serde::Serialize)]
pub struct ParameterGestureEnd {
    pub closed: bool,
    pub snapshot: EditReply,
}

pub(crate) trait DesktopScoreReply {
    type Wire: serde::Serialize;

    fn desktop_reply(self) -> Self::Wire;
}

impl DesktopScoreReply for ProjectSnapshot {
    type Wire = EditReply;

    fn desktop_reply(self) -> Self::Wire {
        self.into()
    }
}

impl DesktopScoreReply for EditReply {
    type Wire = Self;

    fn desktop_reply(self) -> Self::Wire {
        self
    }
}

impl<T: serde::Serialize> DesktopScoreReply for (ProjectSnapshot, T) {
    type Wire = (EditReply, T);

    fn desktop_reply(self) -> Self::Wire {
        (self.0.into(), self.1)
    }
}

// The hosted command and its desktop adapter share one signature and body.
// A module can use the command's name without changing its Rust callers.
macro_rules! score_command {
    ([$($attr:tt)*] $(#[$meta:meta])* $vis:vis async fn $name:ident(
        $($arg:ident: $ty:ty),* $(,)?
    ) -> Result<$reply:ty, $error:ty> $body:block) => {
        $(#[$meta])* $vis async fn $name($($arg: $ty),*) -> Result<$reply, $error> $body

        pub(crate) mod $name {
            use super::*;
            use $crate::commands::score_ipc::DesktopScoreReply;

            $(#[$meta])* #[tauri::command $($attr)*]
            pub async fn $name($($arg: $ty),*) -> Result<<$reply as DesktopScoreReply>::Wire, $error> {
                super::$name($($arg),*).await.map(DesktopScoreReply::desktop_reply)
            }
        }
    };
    ([$($attr:tt)*] $(#[$meta:meta])* $vis:vis fn $name:ident(
        $($arg:ident: $ty:ty),* $(,)?
    ) -> Result<$reply:ty, $error:ty> $body:block) => {
        $(#[$meta])* $vis fn $name($($arg: $ty),*) -> Result<$reply, $error> $body

        pub(crate) mod $name {
            use super::*;
            use $crate::commands::score_ipc::DesktopScoreReply;

            $(#[$meta])* #[tauri::command $($attr)*]
            pub fn $name($($arg: $ty),*) -> Result<<$reply as DesktopScoreReply>::Wire, $error> {
                super::$name($($arg),*).map(DesktopScoreReply::desktop_reply)
            }
        }
    };
}

pub(crate) use score_command;

macro_rules! desktop_score_envelope {
    ($name:ident { $score:ident $(, $other:ident)* $(,)? }) => {
        impl $crate::commands::score_ipc::DesktopScoreReply for $name {
            type Wire = $name<$crate::commands::clip_reply::EditReply>;

            fn desktop_reply(self) -> Self::Wire {
                $name { $score: self.$score.into(), $($other: self.$other),* }
            }
        }
    };
}

pub(crate) use desktop_score_envelope;
