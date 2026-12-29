use crate::access;
use crate::access::Info;
use crate::value::Value;

impl Info {
    pub const fn is_read(&self) -> bool {
        matches!(&self.kind, access::Kind::Read)
    }
    pub const fn is_write(&self) -> bool {
        matches!(&self.kind, access::Kind::Write { .. })
    }
    /// Value written by this access, if it's known and if the write always happens
    pub const fn constant_written(&self) -> Option<&Value> {
        match &self.kind {
            access::Kind::Write {
                value: Value::Unknown,
                ..
            } => None,
            access::Kind::Write {
                value,
                potential: false,
            } => Some(value),
            _ => None,
        }
    }
}
