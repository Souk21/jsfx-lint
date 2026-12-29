use crate::rcsubstring::RcSubString;

#[derive(Debug, Clone)]
pub enum VarKind {
    TempString,
    /// `this`, or a name that starts with `this.`
    This,
    /// Name that is in an `instance()` modifier, or that starts with one of its names and a dot
    Instance,
    RefArg {
        /// What is after the argument name and the dot. Empty if there is nothing.
        suffix: RcSubString,
        arg_index: usize,
    },
    Arg {
        arg_index: usize,
    },
    Local,
    Global {
        accessible: bool,
    },
}
