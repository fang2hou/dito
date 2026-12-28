use dito_agent::{Permission as Answer, Permissions};
use dito_core::agents::PermissionStates;
use dito_platform::{Permission, Status, permissions};

pub struct MacPermissions;

impl PermissionStates for MacPermissions {
    fn current(&self) -> Permissions {
        let answer = |permission| match permissions::status(permission) {
            Status::Granted => Answer::Granted,
            Status::Denied => Answer::Denied,
            Status::NotDetermined => Answer::NotDetermined,
        };
        Permissions {
            microphone: answer(Permission::Microphone),
            accessibility: answer(Permission::Accessibility),
            system_audio: answer(Permission::SystemAudio),
        }
    }
}
