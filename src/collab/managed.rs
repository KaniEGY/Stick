//! Explicitly managed Internet rooms. Private rooms, LAN and older hosts
//! do not offer a staff seat. All decisions are made on the hosting device.
use super::*;
use ring::{hmac, pbkdf2};
use std::num::NonZeroU32;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct JoinKey([u8; 32]);

impl std::fmt::Debug for JoinKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[room credential]")
    }
}

impl JoinKey {
    // A promoted admin must be able to admit regular artists without
    // receiving the room password. Only the chosen successor gets this key.
    pub(super) fn derive(code: &str, password: &str) -> Self {
        let mut bytes = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(120_000).unwrap(),
            format!("Stick managed room v1/{code}").as_bytes(),
            password.as_bytes(),
            &mut bytes,
        );
        Self(bytes)
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.0)
    }

    pub(super) fn sign(&self, challenge: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .encode(hmac::sign(&self.key(), challenge.as_bytes()))
    }

    pub(super) fn accepts(&self, challenge: &str, answer: &str) -> bool {
        use base64::Engine;
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(answer) else {
            return false;
        };
        hmac::verify(&self.key(), challenge.as_bytes(), &bytes).is_ok()
    }
}

impl HostShared {
    pub(super) fn challenge(&self) -> io::Result<String> {
        let mut bytes = [0u8; 24];
        getrandom::getrandom(&mut bytes).map_err(|_| io::Error::other("Room unavailable"))?;
        use base64::Engine;
        let prefix = if self.join_key.is_some() {
            "stick-managed-v1/"
        } else {
            ""
        };
        Ok(format!(
            "{prefix}{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }
}

pub(super) fn guest_proof(code: &str, password: &str, challenge: &str) -> String {
    if challenge.starts_with("stick-managed-v1/") {
        JoinKey::derive(code, password).sign(challenge)
    } else {
        proof(password, challenge)
    }
}

impl OnlineSession {
    pub(crate) fn host_managed(
        title: String,
        password: String,
        limit: usize,
        mode: OnlineMode,
        project: AniProject,
        name: String,
        level: u32,
    ) -> Result<Self, String> {
        let mut transfer = Transfer::default();
        transfer.rules.managed = true;
        let snapshot = Packet::Welcome {
            project: Box::new(public_project(project.clone())),
            id: u64::MAX,
            can_draw: false,
            title: title.clone(),
            room_code: "00000000".into(),
        };
        packet_body(&snapshot).map_err(|e| e.to_string())?;
        Self::start_room(
            title, password, limit, mode, project, name, level, None, true, None, transfer,
        )
    }
}

// The code identifies a shared role, not a person. The creator must
// explicitly authorize this class of members for each managed room.
#[derive(Clone)]
pub(crate) struct Staff(Arc<ring::signature::Ed25519KeyPair>);

// Only the public verification key ships in the application. The code
// never travels to another device. It remains a short, shared code:
// do not authorize this role for a private session.
const PUBLIC_KEY: [u8; 32] = [
    205, 17, 74, 245, 233, 170, 247, 64, 2, 120, 7, 111, 229, 210, 194, 53, 147, 131, 86, 231, 143,
    101, 131, 233, 104, 23, 147, 147, 245, 253, 142, 70,
];

impl Staff {
    pub(crate) fn activate(code: &str) -> Option<Self> {
        use ring::signature::KeyPair;
        if code.is_empty() || code.len() > 64 {
            return None;
        }
        let mut seed = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(210_000).unwrap(),
            b"Stick shared staff credential v1",
            code.as_bytes(),
            &mut seed,
        );
        let key = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed).ok()?;
        seed.fill(0);
        (key.public_key().as_ref() == PUBLIC_KEY).then(|| Self(Arc::new(key)))
    }
    pub(super) fn response(&self, challenge: &str, route: &str) -> String {
        use base64::Engine;
        let message = format!("Stick staff seat/{route}/{challenge}");
        base64::engine::general_purpose::STANDARD.encode(self.0.sign(message.as_bytes()).as_ref())
    }
}

pub(super) fn verify_staff(challenge: &str, route: &str, response: &str) -> bool {
    use base64::Engine;
    use ring::signature;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(response) else {
        return false;
    };
    let message = format!("Stick staff seat/{route}/{challenge}");
    #[cfg(not(test))]
    let verifier = signature::UnparsedPublicKey::new(&signature::ED25519, PUBLIC_KEY);
    #[cfg(test)]
    let verifier = {
        // Integration tests exercise the same protocol with an unrelated
        // signing key, without checking the real PIN into the repository.
        use signature::KeyPair;
        signature::UnparsedPublicKey::new(
            &signature::ED25519,
            test_role().0.public_key().as_ref().to_vec(),
        )
    };
    verifier.verify(message.as_bytes(), &bytes).is_ok()
}

impl OnlineSession {
    pub(crate) fn join_managed(
        address: String,
        name: String,
        level: u32,
        mode: OnlineMode,
        staff: Staff,
        cap: u32,
    ) -> Result<Self, String> {
        if !address.starts_with("iroh-") {
            return Err("Internet rooms only".into());
        }
        Self::join_room_internal(
            address,
            String::new(),
            name,
            level,
            mode,
            false,
            String::new(),
            false,
            cap,
            Some(staff),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_handoff_retains_the_room_password_without_sending_it() {
        let key = JoinKey::derive("00112233", "studio-A");
        let challenge = "stick-managed-v1/example";
        let token = guest_proof("00112233", "studio-A", challenge);
        assert!(key.accepts(challenge, &token));
        assert!(!key.accepts("stick-managed-v1/next", &token));
        assert!(!key.accepts(challenge, &guest_proof("00112233", "studio-B", challenge)));
        assert!(!format!("{key:?}").contains("studio-A"));
        assert_eq!(
            guest_proof("00112233", "original", "legacy"),
            proof("original", "legacy")
        );
    }
}

#[cfg(test)]
pub(super) fn test_role() -> Staff {
    Staff(Arc::new(
        ring::signature::Ed25519KeyPair::from_seed_unchecked(&[91; 32]).unwrap(),
    ))
}

#[test]
fn staff_proof_is_bound_to_this_session_and_endpoint() {
    let reply = test_role().response("first", "room-a");
    assert!(verify_staff("first", "room-a", &reply));
    assert!(!verify_staff("second", "room-a", &reply));
    assert!(!verify_staff("first", "room-b", &reply));
    assert!(!verify_staff("first", "room-a", "invalid"));
}
