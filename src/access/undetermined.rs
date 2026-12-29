use std::rc::Rc;

use uuid::Uuid;

use crate::access::var_kind::VarKind;
use crate::access::{self, Info, Origin, ResolvedName, Undetermined, WithinFunction};
use crate::functions::Fun;
use crate::names::{self, RelativeName, Resolution};

impl ResolvedName {
    /// Name that doesn't depend on the calls of the function
    pub fn direct(relative: RelativeName) -> Self {
        let relative = Rc::new(relative);
        Self {
            source: relative.clone(),
            relative,
            calls: None,
        }
    }
}

impl Undetermined {
    pub fn to_within_function(&self, fun: &Fun) -> WithinFunction {
        let (var_kind, name) = if let Some(name) = &self.name {
            let var_kind = VarKind::from_relative_name(&name.relative, true);
            (var_kind, Some(name.clone()))
        } else if self.info.accessed_as.as_str() == "#" {
            (VarKind::TempString, None)
        } else {
            match names::resolve_variable(&self.info.accessed_as, Some(fun)) {
                Resolution::Own { declaration } => (fun.own_var_kind(declaration), None),
                Resolution::Relative {
                    relative,
                    is_accessible,
                    ..
                } => (
                    VarKind::from_relative_name(&relative, is_accessible),
                    Some(ResolvedName::direct(relative)),
                ),
            }
        };
        let uuid = Uuid::new_v4();
        let origin = match (&self.origin, &var_kind) {
            (Origin::Undetermined, VarKind::This) => Origin::This(uuid),
            (Origin::Undetermined, VarKind::Instance) => Origin::Instance(uuid),
            (Origin::Undetermined, VarKind::RefArg { .. }) => Origin::Ref(uuid),
            (origin, _) => origin.clone(),
        };
        let mut info = self.info.clone();
        if let access::Kind::Write { value, .. } = &mut info.kind {
            *value = fun.resolve_value(value);
        }
        WithinFunction {
            info,
            var_kind,
            name,
            uuid,
            origin,
        }
    }

    pub fn to_potential(&self) -> Self {
        let mut new = self.clone();
        if let Self {
            info:
                Info {
                    kind: access::Kind::Write { potential, .. },
                    ..
                },
            ..
        } = &mut new
        {
            *potential = true;
        }
        new
    }
}
