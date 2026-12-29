//! Finds a 1:1 DM's other person from the group id itself. A DM's group id is derived from its
//! two people (`messaging::dm_uuid`), so this works no matter who else holds permissions in the
//! group (an agent owner's read-only oversight, for example), where counting members does not.

use std::str::FromStr;
use std::sync::OnceLock;

use blake2::digest::consts::U32;
use blake2::{Blake2b, Digest};
use myso_sdk_types::{Address, TypeTag};

/// Matches `DM_UUID_PREFIX` in `messaging.move`.
const DM_UUID_PREFIX: &str = "dm:";

/// Group id derivation for the deployed messaging package.
#[derive(Debug, Clone)]
pub struct DmDerivation {
    namespace: Address,
    group_tag: TypeTag,
}

impl DmDerivation {
    pub fn new(namespace_id: &str, messaging_package_id: &str) -> Option<Self> {
        let namespace = Address::from_str(namespace_id.trim()).ok()?;
        let group_tag = TypeTag::from_str(&format!(
            "{}::encryption_history::PermissionedGroupTag",
            messaging_package_id.trim()
        ))
        .ok()?;
        Some(Self {
            namespace,
            group_tag,
        })
    }

    /// `PermissionedGroup<Messaging>` id for a group uuid (same as the SDK's `derive.groupId`).
    pub fn group_id(&self, uuid: &str) -> Option<String> {
        let key = bcs::to_bytes(uuid).ok()?;
        Some(
            self.namespace
                .derive_object_id(&self.group_tag, &key)
                .to_string()
                .to_ascii_lowercase(),
        )
    }

    /// The member that forms `group_id`'s DM pair with `sender`, if `group_id` is their DM.
    pub fn dm_peer<'a>(
        &self,
        group_id: &str,
        sender: &str,
        members: impl IntoIterator<Item = &'a String>,
    ) -> Option<String> {
        let group_id = group_id.to_ascii_lowercase();
        members
            .into_iter()
            .filter(|m| !m.eq_ignore_ascii_case(sender))
            .find(|m| {
                dm_uuid(sender, m)
                    .and_then(|uuid| self.group_id(&uuid))
                    .is_some_and(|id| id == group_id)
            })
            .cloned()
    }
}

/// `"dm:"` + hex(blake2b256(lower address bytes ‖ higher address bytes)).
pub fn dm_uuid(a: &str, b: &str) -> Option<String> {
    let a = Address::from_str(a.trim()).ok()?;
    let b = Address::from_str(b.trim()).ok()?;
    let (lo, hi) = if a.inner() <= b.inner() { (a, b) } else { (b, a) };
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(lo.inner());
    hasher.update(hi.inner());
    Some(format!("{DM_UUID_PREFIX}{}", hex::encode(hasher.finalize())))
}

static SHARED: OnceLock<Option<DmDerivation>> = OnceLock::new();

/// From `MESSAGING_NAMESPACE_ID` + `MESSAGING_PACKAGE_ID`; `None` when either is unset.
pub fn shared() -> Option<&'static DmDerivation> {
    SHARED
        .get_or_init(|| {
            let namespace = std::env::var("MESSAGING_NAMESPACE_ID").ok()?;
            let package = std::env::var("MESSAGING_PACKAGE_ID").ok()?;
            DmDerivation::new(&namespace, &package)
        })
        .as_ref()
}

/// Installs the process-wide derivation before first use (tests). False when already set.
pub fn install(derivation: DmDerivation) -> bool {
    SHARED.set(Some(derivation)).is_ok()
}

/// The DM peer of `sender` in `group_id`. Without a configured namespace, falls back to "the
/// only other member".
pub fn resolve_dm_peer(group_id: &str, sender: &str, members: &[String]) -> Option<String> {
    if let Some(derivation) = shared() {
        return derivation.dm_peer(group_id, sender, members);
    }
    let mut peers = members.iter().filter(|m| !m.eq_ignore_ascii_case(sender));
    match (peers.next(), peers.next()) {
        (Some(peer), None) => Some(peer.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMESPACE: &str = "0x00000000000000000000000000000000000000000000000000000000000000aa";
    const PACKAGE: &str = "0x000000000000000000000000000000000000000000000000000000000000e110";

    fn addr(byte: &str) -> String {
        format!("0x{:0>64}", byte)
    }

    /// Same value as `dm_uuid_known_value` (Move), the TS SDK and Swift tests.
    #[test]
    fn dm_uuid_matches_move() {
        assert_eq!(
            dm_uuid("0x1", "0x2").unwrap(),
            "dm:3b2badc3d858b0b6120818c8c8c0c4c5f82376b8cfcd213be46db8e6321febc9"
        );
        assert_eq!(dm_uuid("0x2", "0x1"), dm_uuid("0x1", "0x2"));
    }

    /// Same id the TS SDK's `derive.groupId` gives for this namespace, package and uuid.
    #[test]
    fn group_id_matches_the_sdk() {
        let derivation = DmDerivation::new(NAMESPACE, PACKAGE).unwrap();
        assert_eq!(
            derivation.group_id(&dm_uuid("0x1", "0x2").unwrap()).unwrap(),
            "0x08411bba10a6c0a6dbbf4fbbeb72b7b366be06c105cfced8277765a2a0cb0e7b"
        );
    }

    #[test]
    fn finds_the_pair_member_even_with_an_extra_reader() {
        let derivation = DmDerivation::new(NAMESPACE, PACKAGE).unwrap();
        let (agent, bob, owner) = (addr("a1"), addr("b0b"), addr("0e"));
        let group_id = derivation.group_id(&dm_uuid(&agent, &bob).unwrap()).unwrap();
        let members = vec![agent.clone(), bob.clone(), owner.clone()];

        assert_eq!(derivation.dm_peer(&group_id, &bob, &members), Some(agent.clone()));
        assert_eq!(derivation.dm_peer(&group_id, &agent, &members), Some(bob.clone()));
        // The owner only oversees: it isn't one of the pair.
        assert_eq!(derivation.dm_peer(&group_id, &owner, &members), None);
    }

    #[test]
    fn a_group_with_one_other_member_is_not_a_dm() {
        let derivation = DmDerivation::new(NAMESPACE, PACKAGE).unwrap();
        let (alice, bob) = (addr("a11ce"), addr("b0b"));
        let group_id = derivation.group_id("550e8400-e29b-41d4-a716-446655440000").unwrap();
        assert_eq!(derivation.dm_peer(&group_id, &alice, &[bob]), None);
    }
}
