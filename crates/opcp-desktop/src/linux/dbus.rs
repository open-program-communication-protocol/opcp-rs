//! `org.freedesktop.Application`, for `DBusActivatable` programs.

use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::Value;

use super::env::Env;

const INTERFACE: &str = "org.freedesktop.Application";
/// The default reply timeout of the reference bus.
const TIMEOUT: Duration = Duration::from_secs(25);

/// The object path of a program: `/` and its ID with `.` as `/` and `-` as
/// `_`.
pub fn object_path(id: &str) -> String {
    format!("/{}", id.replace('.', "/").replace('-', "_"))
}

async fn connect(env: &Env) -> zbus::Result<zbus::Connection> {
    match &env.session_bus {
        Some(address) => {
            zbus::connection::Builder::address(address.as_str())?
                .build()
                .await
        }
        None => zbus::Connection::session().await,
    }
}

async fn call<B>(env: &Env, id: &str, method: &str, body: &B) -> bool
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    let attempt = async {
        let conn = connect(env).await?;
        conn.call_method(
            Some(id),
            object_path(id).as_str(),
            Some(INTERFACE),
            method,
            body,
        )
        .await
    };
    matches!(tokio::time::timeout(TIMEOUT, attempt).await, Ok(Ok(_)))
}

/// `Activate`, without platform data.
pub async fn activate(env: &Env, id: &str) -> bool {
    let platform_data: HashMap<&str, Value<'_>> = HashMap::new();
    call(env, id, "Activate", &(platform_data,)).await
}

/// `Open` with these URIs, without platform data.
pub async fn open(env: &Env, id: &str, uris: &[String]) -> bool {
    let platform_data: HashMap<&str, Value<'_>> = HashMap::new();
    call(env, id, "Open", &(uris, platform_data)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_paths() {
        assert_eq!(object_path("org.gnome.Nautilus"), "/org/gnome/Nautilus");
        assert_eq!(object_path("org.example.my-app"), "/org/example/my_app");
    }
}
