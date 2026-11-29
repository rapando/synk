//! Guest receive on the app side (SPEC §4 "Guest receive", PROTOCOL §13): choosing the
//! network interface the link is made on, and the views the UI shows.
//!
//! The engine ([`synk_core::guest`]) leaves the interface to the caller. The rule is:
//! one private IPv4 address of a Wi-Fi or Ethernet interface that is up, never a VPN,
//! tunnel, bridge, virtual, sharing, peer-to-peer wireless, mobile-broadband or
//! point-to-point interface. With none there is no link ("no local network").

use std::net::Ipv4Addr;

use netdev::interface::types::InterfaceType;
use synk_core::guest::{GuestInterface, GuestOffer};

use crate::api::types::{GuestFileView, GuestOfferView};

/// What the chooser needs to know about one interface (a plain copy, so the rule can be
/// tested without a network).
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub name: String,
    pub kind: InterfaceType,
    pub up: bool,
    pub loopback: bool,
    pub point_to_point: bool,
    pub physical: bool,
    /// Whether this interface carries the default route.
    pub default: bool,
    /// IPv4 addresses with their prefix lengths.
    pub v4: Vec<(Ipv4Addr, u8)>,
}

/// Name prefixes of interfaces that are never used, whatever their type says: tunnels,
/// VPNs, bridges, virtual machines and containers, Internet Sharing, peer-to-peer
/// wireless (AWDL, low-latency WLAN), and cellular.
const DENIED_PREFIXES: &[&str] = &[
    "utun",
    "tun",
    "tap",
    "ppp",
    "ipsec",
    "gif",
    "stf",
    "bridge",
    "br-",
    "awdl",
    "llw",
    "ap",
    "vmenet",
    "vmnet",
    "vnic",
    "vboxnet",
    "veth",
    "docker",
    "virbr",
    "anpi",
    "wg",
    "tailscale",
    "zt",
    "pdp_ip",
    "rmnet",
    "ccmni",
    "p2p",
    "wifi-aware",
    "lo",
];

fn kind_allowed(kind: InterfaceType) -> bool {
    matches!(
        kind,
        InterfaceType::Ethernet
            | InterfaceType::GigabitEthernet
            | InterfaceType::FastEthernetT
            | InterfaceType::FastEthernetFx
            | InterfaceType::Wireless80211
    )
}

fn name_allowed(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !DENIED_PREFIXES.iter().any(|p| n.starts_with(p))
}

/// Every interface a link may be made on, the default route first, then by name; within
/// one interface the first private address.
fn usable(candidates: &[Candidate]) -> Vec<GuestInterface> {
    let mut usable: Vec<(&Candidate, GuestInterface)> = candidates
        .iter()
        .filter(|c| {
            c.up && !c.loopback
                && !c.point_to_point
                && c.physical
                && kind_allowed(c.kind)
                && name_allowed(&c.name)
        })
        .filter_map(|c| {
            c.v4.iter()
                .find_map(|(addr, prefix)| GuestInterface::new(*addr, *prefix).ok())
                .map(|g| (c, g))
        })
        .collect();
    usable.sort_by(|a, b| {
        b.0.default
            .cmp(&a.0.default)
            .then_with(|| a.0.name.cmp(&b.0.name))
    });
    usable.into_iter().map(|(_, g)| g).collect()
}

/// The interface to make a link on, or `None` ("no local network").
pub(crate) fn choose(candidates: &[Candidate]) -> Option<GuestInterface> {
    usable(candidates).first().copied()
}

/// Whether `addr` is still the address of a usable interface (the link ends when not).
pub(crate) fn still_usable(candidates: &[Candidate], addr: Ipv4Addr) -> bool {
    usable(candidates).iter().any(|g| g.addr == addr)
}

/// The machine's interfaces now.
pub(crate) fn local_candidates() -> Vec<Candidate> {
    let default_index = netdev::get_default_interface().ok().map(|i| i.index);
    netdev::get_interfaces()
        .into_iter()
        .map(|i| Candidate {
            default: Some(i.index) == default_index,
            up: i.is_up() && i.is_running(),
            loopback: i.is_loopback(),
            point_to_point: i.is_point_to_point() || i.is_tun(),
            physical: i.is_physical(),
            v4: i.ipv4.iter().map(|n| (n.addr(), n.prefix_len())).collect(),
            name: i.name,
            kind: i.if_type,
        })
        .collect()
}

pub(crate) fn offer_view(o: &GuestOffer) -> GuestOfferView {
    GuestOfferView {
        batch: o.batch.to_base64(),
        device: o.device.clone(),
        from: o.from.to_string(),
        files: o
            .files
            .iter()
            .map(|f| GuestFileView {
                name: f.name.clone(),
                size: i64::try_from(f.size).unwrap_or(i64::MAX),
            })
            .collect(),
        total_bytes: i64::try_from(o.total).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wifi(name: &str, addr: [u8; 4]) -> Candidate {
        Candidate {
            name: name.into(),
            kind: InterfaceType::Wireless80211,
            up: true,
            loopback: false,
            point_to_point: false,
            physical: true,
            default: false,
            v4: vec![(Ipv4Addr::from(addr), 24)],
        }
    }

    fn chosen(c: &[Candidate]) -> Option<Ipv4Addr> {
        choose(c).map(|g| g.addr)
    }

    #[test]
    fn uses_wifi_or_ethernet_with_a_private_address() {
        assert_eq!(
            chosen(&[wifi("en0", [192, 168, 1, 20])]),
            Some(Ipv4Addr::new(192, 168, 1, 20))
        );
        let mut eth = wifi("en5", [10, 0, 0, 7]);
        eth.kind = InterfaceType::Ethernet;
        assert_eq!(chosen(&[eth]), Some(Ipv4Addr::new(10, 0, 0, 7)));
    }

    #[test]
    fn never_uses_tunnels_bridges_sharing_or_peer_to_peer() {
        for name in [
            "utun4",
            "bridge100",
            "awdl0",
            "llw0",
            "ap1",
            "vmenet0",
            "lo0",
        ] {
            assert_eq!(chosen(&[wifi(name, [192, 168, 2, 2])]), None, "{name}");
        }
        let mut vpn = wifi("en9", [10, 8, 0, 2]);
        vpn.point_to_point = true;
        assert_eq!(chosen(&[vpn]), None);
        let mut p2p = wifi("en7", [192, 168, 3, 3]);
        p2p.kind = InterfaceType::PeerToPeerWireless;
        assert_eq!(chosen(&[p2p]), None);
        let mut virt = wifi("en8", [192, 168, 4, 4]);
        virt.physical = false;
        assert_eq!(chosen(&[virt]), None);
        let mut down = wifi("en0", [192, 168, 5, 5]);
        down.up = false;
        assert_eq!(chosen(&[down]), None);
    }

    #[test]
    fn refuses_public_link_local_and_shared_address_space() {
        for addr in [[8, 8, 8, 8], [169, 254, 1, 1], [100, 64, 0, 9]] {
            assert_eq!(chosen(&[wifi("en0", addr)]), None, "{addr:?}");
        }
    }

    #[test]
    fn prefers_the_default_route_interface() {
        let a = wifi("en0", [192, 168, 1, 20]);
        let mut b = wifi("en1", [10, 1, 1, 4]);
        b.default = true;
        assert_eq!(chosen(&[a, b]), Some(Ipv4Addr::new(10, 1, 1, 4)));
    }

    #[test]
    fn a_link_stays_usable_while_its_address_is() {
        let a = wifi("en0", [192, 168, 1, 20]);
        assert!(still_usable(
            std::slice::from_ref(&a),
            Ipv4Addr::new(192, 168, 1, 20)
        ));
        assert!(!still_usable(&[a], Ipv4Addr::new(192, 168, 1, 21)));
        assert!(!still_usable(&[], Ipv4Addr::new(192, 168, 1, 20)));
    }

    #[test]
    fn none_without_candidates() {
        assert_eq!(chosen(&[]), None);
    }
}
