use crate::access::Origin;
use uuid::Uuid;

impl Origin {
    pub const fn get_uuid(&self) -> Option<&Uuid> {
        match self {
            Self::This(uuid) | Self::Instance(uuid) | Self::Ref(uuid) => Some(uuid),
            Self::Undetermined | Self::Global => None,
        }
    }
}
