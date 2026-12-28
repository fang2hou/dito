use dito_agent::Permissions;
use dito_core::agents::PermissionStates;
use dito_platform::Permission;

use super::permission_answer;

pub struct MacPermissions;

impl PermissionStates for MacPermissions {
    fn current(&self) -> Permissions {
        Permissions {
            microphone: permission_answer(Permission::Microphone),
            accessibility: permission_answer(Permission::Accessibility),
            system_audio: permission_answer(Permission::SystemAudio),
        }
    }
}
