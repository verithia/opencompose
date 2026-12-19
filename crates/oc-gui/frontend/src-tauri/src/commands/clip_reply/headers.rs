//! Collections outside the owner tables may be as large as the notes
//! themselves. Retain them from the stamped base or send a descendant edit.
//! A field absent on either side stays in its native serde representation.
use super::children::{Change, automation, serialized};
use oc_dsl::{ast, authored};
use serde::Serialize;

#[derive(Default, Debug, Clone, Serialize)]
pub(super) struct Headers(Vec<(&'static str, Option<Change>)>);

impl Headers {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn compare<T: Serialize>(
        &mut self,
        name: &'static str,
        old: &T,
        new: &T,
        refine: impl FnOnce(&T, &T) -> Option<Option<Change>>,
    ) {
        if std::ptr::eq(old, new) {
            self.0.push((name, None));
        } else if let Some(edit) = refine(old, new).or_else(|| serialized(old, new)) {
            self.0.push((name, edit));
        }
    }
}

// Use the same typed field list to compute, omit, and copy metadata.
// The score properties' audio pool is always handled in its own column.
macro_rules! headers {
    (@refine) => { |_, _| None };
    (@refine $refine:path) => { $refine };
    ($compare:ident, $omit:ident, $copy:ident, $ty:ty, $($field:ident if $test:expr $(=> $refine:path)?),+ $(,)?) => {
        impl Headers {
            pub(super) fn $compare(old: &$ty, new: &$ty) -> Self {
                let mut headers = Self::default();
                $(if ($test)(old) && ($test)(new) {
                    headers.compare(
                        stringify!($field), &old.$field, &new.$field, headers!(@refine $($refine)?),
                    );
                })+
                headers
            }

            pub(super) fn $omit(&self, view: &mut $ty) {
                for (name, _) in &self.0 {
                    match *name {
                        $(stringify!($field) => view.$field = Default::default(),)+
                        _ => unreachable!("header from another schema"),
                    }
                }
            }

            pub(super) fn $copy(&self, project: &$ty, view: &mut $ty) {
                $(if !self.0.iter().any(|(name, _)| *name == stringify!($field)) {
                    view.$field = project.$field.clone();
                })+
            }
        }
    }
}

headers!(score, omit_score, copy_score, ast::Project,
    sections if |p: &ast::Project| !p.sections.is_empty(),
    markers if |p: &ast::Project| !p.markers.is_empty(),
    groups if |p: &ast::Project| !p.groups.is_empty(),
    master if |p: &ast::Project| p.master.is_some() => automation::master,
    properties if |_: &ast::Project| true,
);

headers!(authored, omit_authored, copy_authored, authored::Project,
    sections if |p: &authored::Project| !p.sections.is_empty(),
    markers if |p: &authored::Project| !p.markers.is_empty(),
    placement_groups if |p: &authored::Project| !p.placement_groups.is_empty(),
    master if |p: &authored::Project| p.master.is_some(),
    controls if |p: &authored::Project| !p.controls.sources.is_empty() || !p.controls.links.is_empty(),
    clock if |_: &authored::Project| true,
    length_spellings if |p: &authored::Project| p.length_spellings != Default::default(),
);
