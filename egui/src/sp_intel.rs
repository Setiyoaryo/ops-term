//! Universal Multi-Vendor Service-Provider (SP) CLI Intent Translator & Smart Pivot.
//!
//! Translates ~50 read-only SP diagnostic intents across BGP, BFD, OSPF, IS-IS,
//! MPLS (LDP/RSVP), Segment Routing (SR-MPLS/SRv6), L2VPN (VPWS/VPLS/EVPN),
//! L3VPN (VRF/VPNv4/VPNv6), Interfaces/Optics, and System/Logs into exact CLI
//! syntax for:
//! - IP Infusion OcNOS
//! - Juniper Junos
//! - Cisco IOS-XR
//! - Cisco IOS / IOS-XE
//! - Huawei VRP
//! - MikroTik RouterOS v7
//! - Arista EOS
//!
//! Also parses selected terminal tokens (IP/Prefix, Interface, MPLS Label/SID,
//! RD/RT, VC-ID, VRF) into vendor-specific right-click pivot commands and scores
//! CLI outputs for SP protocol anomalies.

use crate::button_bar::DetectedVendor;
use regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpVendor {
    OcNos,
    Juniper,
    CiscoXr,
    CiscoIos,
    Huawei,
    Mikrotik,
    Arista,
    Linux,
    Generic,
}

impl SpVendor {
    pub const ALL_SELECTABLE: [Self; 8] = [
        Self::Juniper,
        Self::OcNos,
        Self::CiscoXr,
        Self::CiscoIos,
        Self::Huawei,
        Self::Mikrotik,
        Self::Arista,
        Self::Linux,
    ];

    pub fn from_detected(v: DetectedVendor) -> Self {
        match v {
            DetectedVendor::OcNos => Self::OcNos,
            DetectedVendor::Juniper => Self::Juniper,
            DetectedVendor::CiscoXr => Self::CiscoXr,
            DetectedVendor::CiscoIos => Self::CiscoIos,
            DetectedVendor::Huawei => Self::Huawei,
            DetectedVendor::Mikrotik => Self::Mikrotik,
            DetectedVendor::Arista => Self::Arista,
            DetectedVendor::Linux => Self::Linux,
            DetectedVendor::Generic => Self::Generic,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OcNos => "IP Infusion OcNOS",
            Self::Juniper => "Juniper Junos",
            Self::CiscoXr => "Cisco IOS-XR",
            Self::CiscoIos => "Cisco IOS / XE",
            Self::Huawei => "Huawei VRP",
            Self::Mikrotik => "MikroTik RouterOS",
            Self::Arista => "Arista EOS",
            Self::Linux => "Linux / FRR",
            Self::Generic => "Auto / Generic",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::OcNos => "OCNOS",
            Self::Juniper => "JUNOS",
            Self::CiscoXr => "IOS-XR",
            Self::CiscoIos => "IOS-XE",
            Self::Huawei => "HUAWEI",
            Self::Mikrotik => "ROS",
            Self::Arista => "EOS",
            Self::Linux => "LINUX",
            Self::Generic => "AUTO",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SpIntent {
    pub id: &'static str,
    pub protocol: &'static str,
    pub title: &'static str,
    pub keywords: &'static str,
    pub ocnos: Option<&'static str>,
    pub juniper: Option<&'static str>,
    pub cisco_xr: Option<&'static str>,
    pub cisco_ios: Option<&'static str>,
    pub huawei: Option<&'static str>,
    pub mikrotik: Option<&'static str>,
    pub arista: Option<&'static str>,
    pub linux: Option<&'static str>,
}

impl SpIntent {
    pub fn translate(&self, vendor: SpVendor) -> Option<&'static str> {
        match vendor {
            SpVendor::OcNos => self.ocnos,
            SpVendor::Juniper => self.juniper,
            SpVendor::CiscoXr => self.cisco_xr,
            SpVendor::CiscoIos => self.cisco_ios,
            SpVendor::Huawei => self.huawei,
            SpVendor::Mikrotik => self.mikrotik,
            SpVendor::Arista => self.arista,
            SpVendor::Linux => self.linux,
            SpVendor::Generic => self.juniper.or(self.cisco_ios).or(self.ocnos),
        }
    }
}

pub const SP_INTENTS: &[SpIntent] = &[
    // --- BGP ---
    SpIntent {
        id: "bgp.summary",
        protocol: "BGP",
        title: "BGP Summary (IPv4 Unicast)",
        keywords: "bgp summary peer session ipv4 status",
        ocnos: Some("show bgp summary"),
        juniper: Some("show bgp summary"),
        cisco_xr: Some("show bgp ipv4 unicast summary"),
        cisco_ios: Some("show bgp ipv4 unicast summary"),
        huawei: Some("display bgp peer"),
        mikrotik: Some("/routing/bgp/session/print"),
        arista: Some("show bgp summary"),
        linux: Some("vtysh -c 'show bgp summary'"),
    },
    SpIntent {
        id: "bgp.summary.v6",
        protocol: "BGP",
        title: "BGP Summary (IPv6 Unicast)",
        keywords: "bgp summary ipv6 peer",
        ocnos: Some("show bgp ipv6 unicast summary"),
        juniper: Some("show bgp summary"),
        cisco_xr: Some("show bgp ipv6 unicast summary"),
        cisco_ios: Some("show bgp ipv6 unicast summary"),
        huawei: Some("display bgp ipv6 peer"),
        mikrotik: Some("/routing/bgp/session/print"),
        arista: Some("show bgp ipv6 unicast summary"),
        linux: Some("vtysh -c 'show bgp ipv6 summary'"),
    },
    SpIntent {
        id: "bgp.summary.vpnv4",
        protocol: "BGP",
        title: "BGP VPNv4 Unicast Summary",
        keywords: "bgp vpnv4 l3vpn summary peer",
        ocnos: Some("show bgp vpnv4 unicast summary"),
        juniper: Some("show bgp summary table bgp.l3vpn.0"),
        cisco_xr: Some("show bgp vpnv4 unicast summary"),
        cisco_ios: Some("show bgp vpnv4 unicast all summary"),
        huawei: Some("display bgp vpnv4 all peer"),
        mikrotik: None,
        arista: Some("show bgp vpn-ipv4 summary"),
        linux: None,
    },
    SpIntent {
        id: "bgp.summary.vpnv6",
        protocol: "BGP",
        title: "BGP VPNv6 Unicast Summary",
        keywords: "bgp vpnv6 l3vpn summary peer",
        ocnos: Some("show bgp vpnv6 unicast summary"),
        juniper: Some("show bgp summary table bgp.l3vpn-inet6.0"),
        cisco_xr: Some("show bgp vpnv6 unicast summary"),
        cisco_ios: Some("show bgp vpnv6 unicast all summary"),
        huawei: Some("display bgp vpnv6 all peer"),
        mikrotik: None,
        arista: Some("show bgp vpn-ipv6 summary"),
        linux: None,
    },
    SpIntent {
        id: "bgp.summary.evpn",
        protocol: "BGP",
        title: "BGP L2VPN EVPN Summary",
        keywords: "bgp evpn l2vpn summary peer",
        ocnos: Some("show bgp l2vpn evpn summary"),
        juniper: Some("show bgp summary table bgp.evpn.0"),
        cisco_xr: Some("show bgp l2vpn evpn summary"),
        cisco_ios: Some("show bgp l2vpn evpn summary"),
        huawei: Some("display bgp evpn peer"),
        mikrotik: None,
        arista: Some("show bgp evpn summary"),
        linux: Some("vtysh -c 'show bgp l2vpn evpn summary'"),
    },
    SpIntent {
        id: "bgp.neighbors",
        protocol: "BGP",
        title: "BGP Neighbors Detail",
        keywords: "bgp neighbor detail state notification timer",
        ocnos: Some("show bgp neighbors"),
        juniper: Some("show bgp neighbor"),
        cisco_xr: Some("show bgp neighbors"),
        cisco_ios: Some("show bgp all neighbors"),
        huawei: Some("display bgp peer verbose"),
        mikrotik: Some("/routing/bgp/session/print detail"),
        arista: Some("show bgp neighbors"),
        linux: Some("vtysh -c 'show bgp neighbors'"),
    },
    SpIntent {
        id: "bgp.routes",
        protocol: "BGP",
        title: "BGP Routing Table (IPv4)",
        keywords: "bgp routes table ipv4 prefixes",
        ocnos: Some("show bgp ipv4 unicast"),
        juniper: Some("show route protocol bgp table inet.0"),
        cisco_xr: Some("show bgp ipv4 unicast"),
        cisco_ios: Some("show bgp ipv4 unicast"),
        huawei: Some("display bgp routing-table"),
        mikrotik: Some("/ip/route/print where bgp"),
        arista: Some("show bgp ipv4 unicast"),
        linux: Some("vtysh -c 'show bgp ipv4 unicast'"),
    },
    SpIntent {
        id: "bgp.flap",
        protocol: "BGP",
        title: "BGP Flap / Dampening Statistics",
        keywords: "bgp flap dampening suppressed unstable",
        ocnos: Some("show bgp dampening flap-statistics"),
        juniper: Some("show route damping history"),
        cisco_xr: Some("show bgp dampened-paths"),
        cisco_ios: Some("show bgp ipv4 unicast flap-statistics"),
        huawei: Some("display bgp routing-table dampened"),
        mikrotik: None,
        arista: Some("show bgp dampening flap-statistics"),
        linux: None,
    },
    // --- BFD ---
    SpIntent {
        id: "bfd.sessions",
        protocol: "BFD",
        title: "BFD Sessions Brief",
        keywords: "bfd session brief status down timer",
        ocnos: Some("show bfd sessions"),
        juniper: Some("show bfd session"),
        cisco_xr: Some("show bfd session"),
        cisco_ios: Some("show bfd neighbors"),
        huawei: Some("display bfd session all"),
        mikrotik: Some("/routing/bfd/session/print"),
        arista: Some("show bfd peers"),
        linux: Some("vtysh -c 'show bfd peers brief'"),
    },
    SpIntent {
        id: "bfd.detail",
        protocol: "BFD",
        title: "BFD Sessions Detail",
        keywords: "bfd session detail extensive multiplier interval",
        ocnos: Some("show bfd sessions detail"),
        juniper: Some("show bfd session extensive"),
        cisco_xr: Some("show bfd session detail"),
        cisco_ios: Some("show bfd neighbors details"),
        huawei: Some("display bfd session all verbose"),
        mikrotik: Some("/routing/bfd/session/print detail"),
        arista: Some("show bfd peers detail"),
        linux: Some("vtysh -c 'show bfd peers'"),
    },
    SpIntent {
        id: "bfd.counters",
        protocol: "BFD",
        title: "BFD Counters & Statistics",
        keywords: "bfd counter statistics drop packet",
        ocnos: Some("show bfd counters"),
        juniper: Some("show bfd session extensive"),
        cisco_xr: Some("show bfd counters packet"),
        cisco_ios: Some("show bfd drops"),
        huawei: Some("display bfd statistics"),
        mikrotik: Some("/routing/bfd/session/print stats"),
        arista: Some("show bfd peers counters"),
        linux: Some("vtysh -c 'show bfd peers counters'"),
    },
    // --- OSPF ---
    SpIntent {
        id: "ospf.neighbors",
        protocol: "OSPF",
        title: "OSPF Neighbors",
        keywords: "ospf neighbor adjacency full exstart 2way",
        ocnos: Some("show ip ospf neighbor"),
        juniper: Some("show ospf neighbor"),
        cisco_xr: Some("show ospf neighbor"),
        cisco_ios: Some("show ip ospf neighbor"),
        huawei: Some("display ospf peer brief"),
        mikrotik: Some("/routing/ospf/neighbor/print"),
        arista: Some("show ip ospf neighbor"),
        linux: Some("vtysh -c 'show ip ospf neighbor'"),
    },
    SpIntent {
        id: "ospf.neighbors.detail",
        protocol: "OSPF",
        title: "OSPF Neighbors Detail",
        keywords: "ospf neighbor detail extensive dead timer",
        ocnos: Some("show ip ospf neighbor detail"),
        juniper: Some("show ospf neighbor detail"),
        cisco_xr: Some("show ospf neighbor detail"),
        cisco_ios: Some("show ip ospf neighbor detail"),
        huawei: Some("display ospf peer"),
        mikrotik: Some("/routing/ospf/neighbor/print detail"),
        arista: Some("show ip ospf neighbor detail"),
        linux: Some("vtysh -c 'show ip ospf neighbor detail'"),
    },
    SpIntent {
        id: "ospf.interfaces",
        protocol: "OSPF",
        title: "OSPF Interfaces Brief",
        keywords: "ospf interface cost mtu area timer",
        ocnos: Some("show ip ospf interface"),
        juniper: Some("show ospf interface brief"),
        cisco_xr: Some("show ospf interface brief"),
        cisco_ios: Some("show ip ospf interface brief"),
        huawei: Some("display ospf interface"),
        mikrotik: Some("/routing/ospf/interface/print"),
        arista: Some("show ip ospf interface brief"),
        linux: Some("vtysh -c 'show ip ospf interface brief'"),
    },
    SpIntent {
        id: "ospf.database",
        protocol: "OSPF",
        title: "OSPF LSDB Database",
        keywords: "ospf database lsdb lsa",
        ocnos: Some("show ip ospf database"),
        juniper: Some("show ospf database"),
        cisco_xr: Some("show ospf database"),
        cisco_ios: Some("show ip ospf database"),
        huawei: Some("display ospf lsdb"),
        mikrotik: Some("/routing/ospf/lsa/print"),
        arista: Some("show ip ospf database"),
        linux: Some("vtysh -c 'show ip ospf database'"),
    },
    SpIntent {
        id: "ospf.routes",
        protocol: "OSPF",
        title: "OSPF Routes",
        keywords: "ospf route table",
        ocnos: Some("show ip ospf route"),
        juniper: Some("show ospf route"),
        cisco_xr: Some("show ospf route"),
        cisco_ios: Some("show ip route ospf"),
        huawei: Some("display ospf routing"),
        mikrotik: Some("/ip/route/print where ospf"),
        arista: Some("show ip route ospf"),
        linux: Some("vtysh -c 'show ip ospf route'"),
    },
    // --- IS-IS ---
    SpIntent {
        id: "isis.neighbors",
        protocol: "IS-IS",
        title: "IS-IS Adjacencies / Neighbors",
        keywords: "isis is-is adjacency neighbor up init down",
        ocnos: Some("show isis neighbor"),
        juniper: Some("show isis adjacency"),
        cisco_xr: Some("show isis neighbors"),
        cisco_ios: Some("show isis neighbors"),
        huawei: Some("display isis peer"),
        mikrotik: None,
        arista: Some("show isis neighbors"),
        linux: Some("vtysh -c 'show isis neighbor'"),
    },
    SpIntent {
        id: "isis.neighbors.detail",
        protocol: "IS-IS",
        title: "IS-IS Adjacencies Detail",
        keywords: "isis adjacency detail extensive snpa hold",
        ocnos: Some("show isis neighbor detail"),
        juniper: Some("show isis adjacency detail"),
        cisco_xr: Some("show isis neighbors detail"),
        cisco_ios: Some("show isis neighbors detail"),
        huawei: Some("display isis peer verbose"),
        mikrotik: None,
        arista: Some("show isis neighbors detail"),
        linux: Some("vtysh -c 'show isis neighbor detail'"),
    },
    SpIntent {
        id: "isis.interfaces",
        protocol: "IS-IS",
        title: "IS-IS Interfaces",
        keywords: "isis interface metric circuit level",
        ocnos: Some("show isis interface"),
        juniper: Some("show isis interface"),
        cisco_xr: Some("show isis interface brief"),
        cisco_ios: Some("show isis interface brief"),
        huawei: Some("display isis interface"),
        mikrotik: None,
        arista: Some("show isis interface brief"),
        linux: Some("vtysh -c 'show isis interface'"),
    },
    SpIntent {
        id: "isis.database",
        protocol: "IS-IS",
        title: "IS-IS LSP Database",
        keywords: "isis database lsp lsdb",
        ocnos: Some("show isis database"),
        juniper: Some("show isis database"),
        cisco_xr: Some("show isis database"),
        cisco_ios: Some("show isis database"),
        huawei: Some("display isis lsdb"),
        mikrotik: None,
        arista: Some("show isis database"),
        linux: Some("vtysh -c 'show isis database'"),
    },
    SpIntent {
        id: "isis.hostname",
        protocol: "IS-IS",
        title: "IS-IS Dynamic Hostname Table",
        keywords: "isis hostname system-id mapping",
        ocnos: Some("show isis hostname"),
        juniper: Some("show isis hostname"),
        cisco_xr: Some("show isis hostname"),
        cisco_ios: Some("show isis hostname"),
        huawei: Some("display isis name-table"),
        mikrotik: None,
        arista: Some("show isis hostname"),
        linux: Some("vtysh -c 'show isis hostname'"),
    },
    SpIntent {
        id: "isis.routes",
        protocol: "IS-IS",
        title: "IS-IS Routes",
        keywords: "isis route table",
        ocnos: Some("show isis route"),
        juniper: Some("show isis route"),
        cisco_xr: Some("show isis route"),
        cisco_ios: Some("show ip route isis"),
        huawei: Some("display isis route"),
        mikrotik: None,
        arista: Some("show ip route isis"),
        linux: Some("vtysh -c 'show isis route'"),
    },
    // --- MPLS ---
    SpIntent {
        id: "mpls.ldp.neighbors",
        protocol: "MPLS",
        title: "MPLS LDP Neighbors / Sessions",
        keywords: "mpls ldp neighbor session operational",
        ocnos: Some("show ldp session"),
        juniper: Some("show ldp session"),
        cisco_xr: Some("show mpls ldp neighbor brief"),
        cisco_ios: Some("show mpls ldp neighbor"),
        huawei: Some("display mpls ldp session"),
        mikrotik: Some("/mpls/ldp/neighbor/print"),
        arista: Some("show mpls ldp neighbor"),
        linux: Some("vtysh -c 'show mpls ldp neighbor'"),
    },
    SpIntent {
        id: "mpls.ldp.bindings",
        protocol: "MPLS",
        title: "MPLS LDP Label Bindings (LIB)",
        keywords: "mpls ldp binding lib database label",
        ocnos: Some("show ldp database"),
        juniper: Some("show ldp database"),
        cisco_xr: Some("show mpls ldp bindings"),
        cisco_ios: Some("show mpls ldp bindings"),
        huawei: Some("display mpls ldp lsp"),
        mikrotik: Some("/mpls/ldp/remote-mapping/print"),
        arista: Some("show mpls ldp bindings"),
        linux: Some("vtysh -c 'show mpls ldp binding'"),
    },
    SpIntent {
        id: "mpls.forwarding",
        protocol: "MPLS",
        title: "MPLS Forwarding Table (LFIB)",
        keywords: "mpls forwarding lfib label swap pop push",
        ocnos: Some("show mpls forwarding-table"),
        juniper: Some("show route table mpls.0"),
        cisco_xr: Some("show mpls forwarding"),
        cisco_ios: Some("show mpls forwarding-table"),
        huawei: Some("display mpls lsp"),
        mikrotik: Some("/mpls/forwarding-table/print"),
        arista: Some("show mpls lfib route"),
        linux: Some("vtysh -c 'show mpls table'"),
    },
    SpIntent {
        id: "mpls.interfaces",
        protocol: "MPLS",
        title: "MPLS Interfaces",
        keywords: "mpls interface ldp enabled",
        ocnos: Some("show mpls interface"),
        juniper: Some("show mpls interface"),
        cisco_xr: Some("show mpls interfaces"),
        cisco_ios: Some("show mpls interfaces"),
        huawei: Some("display mpls interface"),
        mikrotik: Some("/mpls/interface/print"),
        arista: Some("show mpls interface"),
        linux: None,
    },
    SpIntent {
        id: "mpls.rsvp",
        protocol: "MPLS",
        title: "MPLS RSVP / TE LSPs",
        keywords: "mpls rsvp te lsp tunnel",
        ocnos: Some("show rsvp session"),
        juniper: Some("show mpls lsp"),
        cisco_xr: Some("show mpls traffic-eng tunnels brief"),
        cisco_ios: Some("show mpls traffic-eng tunnels brief"),
        huawei: Some("display mpls te tunnel-interface"),
        mikrotik: Some("/mpls/traffic-eng/tunnel/print"),
        arista: Some("show rsvp session"),
        linux: None,
    },
    // --- Segment Routing ---
    SpIntent {
        id: "sr.srgb",
        protocol: "SR",
        title: "Segment Routing Global Block (SRGB)",
        keywords: "sr segment-routing srgb label range",
        ocnos: Some("show segment-routing mpls global-block"),
        juniper: Some("show isis overview | match srgb"),
        cisco_xr: Some("show segment-routing mpls connected-prefix-sid-map ipv4"),
        cisco_ios: Some("show segment-routing mpls gb"),
        huawei: Some("display segment-routing srgb"),
        mikrotik: None,
        arista: Some("show isis segment-routing prefix-segments"),
        linux: None,
    },
    SpIntent {
        id: "sr.prefix_sid",
        protocol: "SR",
        title: "SR Prefix-SID / Node-SID Table",
        keywords: "sr segment-routing prefix-sid node-sid label index",
        ocnos: Some("show isis segment-routing prefix-sid-map"),
        juniper: Some("show isis spring"),
        cisco_xr: Some("show segment-routing mapping-server prefix-sid-map ipv4"),
        cisco_ios: Some("show segment-routing mpls mapping-server ipv4"),
        huawei: Some("display segment-routing prefix mpls forwarding"),
        mikrotik: None,
        arista: Some("show isis segment-routing prefix-segments"),
        linux: None,
    },
    SpIntent {
        id: "sr.adj_sid",
        protocol: "SR",
        title: "SR Adjacency-SIDs",
        keywords: "sr segment-routing adjacency-sid adj-sid",
        ocnos: Some("show isis segment-routing adjacency-sid"),
        juniper: Some("show isis adjacency detail | match adj"),
        cisco_xr: Some("show isis adjacency detail"),
        cisco_ios: Some("show segment-routing mpls adjacency-sid"),
        huawei: Some("display segment-routing adjacency mpls forwarding"),
        mikrotik: None,
        arista: Some("show isis segment-routing adjacency-segments"),
        linux: None,
    },
    SpIntent {
        id: "sr.te",
        protocol: "SR",
        title: "SR-TE Policies",
        keywords: "sr-te policy segment-routing color endpoint",
        ocnos: Some("show segment-routing traffic-eng policy"),
        juniper: Some("show spring-traffic-engineering lsp"),
        cisco_xr: Some("show segment-routing traffic-eng policy"),
        cisco_ios: Some("show segment-routing traffic-eng policy all"),
        huawei: Some("display sr-te policy"),
        mikrotik: None,
        arista: Some("show traffic-engineering segment-routing policy"),
        linux: None,
    },
    SpIntent {
        id: "sr.srv6",
        protocol: "SR",
        title: "SRv6 Locators & Local SIDs",
        keywords: "srv6 locator sid end ipv6 segment-routing",
        ocnos: Some("show segment-routing srv6 locator"),
        juniper: Some("show route table inet6.0 protocol isis"),
        cisco_xr: Some("show segment-routing srv6 locator"),
        cisco_ios: Some("show segment-routing srv6 locator"),
        huawei: Some("display segment-routing ipv6 locator verbose"),
        mikrotik: None,
        arista: None,
        linux: Some("ip -6 route show table all | grep seg6"),
    },
    // --- L2VPN ---
    SpIntent {
        id: "l2vpn.summary",
        protocol: "L2VPN",
        title: "L2VPN / Pseudowire Summary",
        keywords: "l2vpn pw pseudowire vc summary status",
        ocnos: Some("show mpls l2-circuit"),
        juniper: Some("show l2circuit connections"),
        cisco_xr: Some("show l2vpn xconnect summary"),
        cisco_ios: Some("show xconnect all"),
        huawei: Some("display mpls l2vc"),
        mikrotik: Some("/interface/vpls/print"),
        arista: Some("show patch panel"),
        linux: None,
    },
    SpIntent {
        id: "l2vpn.vpws",
        protocol: "L2VPN",
        title: "L2VPN VPWS / Xconnect Detail",
        keywords: "l2vpn vpws xconnect l2circuit detail vc-id mtu",
        ocnos: Some("show mpls l2-circuit detail"),
        juniper: Some("show l2circuit connections extensive"),
        cisco_xr: Some("show l2vpn xconnect"),
        cisco_ios: Some("show mpls l2transport vc"),
        huawei: Some("display mpls l2vc verbose"),
        mikrotik: Some("/interface/vpls/monitor 0 once"),
        arista: Some("show patch panel detail"),
        linux: None,
    },
    SpIntent {
        id: "l2vpn.vpls",
        protocol: "L2VPN",
        title: "L2VPN VPLS / Bridge-Domain",
        keywords: "l2vpn vpls bridge-domain vsi",
        ocnos: Some("show mpls vpls"),
        juniper: Some("show vpls connections"),
        cisco_xr: Some("show l2vpn bridge-domain brief"),
        cisco_ios: Some("show l2vpn service vfi all"),
        huawei: Some("display vsi"),
        mikrotik: Some("/interface/vpls/print detail"),
        arista: None,
        linux: None,
    },
    SpIntent {
        id: "l2vpn.evpn.mac",
        protocol: "L2VPN",
        title: "EVPN MAC Table / Database",
        keywords: "l2vpn evpn mac table",
        ocnos: Some("show evpn mac"),
        juniper: Some("show evpn database"),
        cisco_xr: Some("show evpn evi mac"),
        cisco_ios: Some("show l2vpn evpn mac"),
        huawei: Some("display evpn mac routing-table"),
        mikrotik: None,
        arista: Some("show bgp evpn route-type mac-ip"),
        linux: Some("vtysh -c 'show evpn mac vni all'"),
    },
    SpIntent {
        id: "l2vpn.evpn.evi",
        protocol: "L2VPN",
        title: "EVPN Instances (EVI)",
        keywords: "l2vpn evpn evi instance",
        ocnos: Some("show evpn evi"),
        juniper: Some("show evpn instance"),
        cisco_xr: Some("show evpn evi"),
        cisco_ios: Some("show l2vpn evpn evi detail"),
        huawei: Some("display evpn vpn-instance"),
        mikrotik: None,
        arista: Some("show bgp evpn instance"),
        linux: Some("vtysh -c 'show evpn vni'"),
    },
    // --- L3VPN ---
    SpIntent {
        id: "l3vpn.vrf",
        protocol: "L3VPN",
        title: "L3VPN / VRF List",
        keywords: "l3vpn vrf routing-instance vpn-instance rd",
        ocnos: Some("show ip vrf"),
        juniper: Some("show route instance"),
        cisco_xr: Some("show vrf all"),
        cisco_ios: Some("show vrf"),
        huawei: Some("display ip vpn-instance"),
        mikrotik: Some("/ip/vrf/print"),
        arista: Some("show vrf"),
        linux: Some("ip vrf show"),
    },
    SpIntent {
        id: "l3vpn.vrf.detail",
        protocol: "L3VPN",
        title: "L3VPN / VRF Detail (RD & Route-Targets)",
        keywords: "l3vpn vrf detail rd rt route-target import export",
        ocnos: Some("show ip vrf detail"),
        juniper: Some("show route instance detail"),
        cisco_xr: Some("show vrf all detail"),
        cisco_ios: Some("show vrf detail"),
        huawei: Some("display ip vpn-instance verbose"),
        mikrotik: Some("/ip/vrf/print detail"),
        arista: Some("show vrf"),
        linux: None,
    },
    SpIntent {
        id: "l3vpn.vpnv4.routes",
        protocol: "L3VPN",
        title: "BGP VPNv4 Routes Table",
        keywords: "l3vpn bgp vpnv4 route table label",
        ocnos: Some("show bgp vpnv4 unicast"),
        juniper: Some("show route table bgp.l3vpn.0"),
        cisco_xr: Some("show bgp vpnv4 unicast"),
        cisco_ios: Some("show bgp vpnv4 unicast all"),
        huawei: Some("display bgp vpnv4 all routing-table"),
        mikrotik: None,
        arista: Some("show bgp vpn-ipv4"),
        linux: None,
    },
    // --- Interfaces & Optics ---
    SpIntent {
        id: "intf.brief",
        protocol: "IFACE",
        title: "Interfaces Brief / Terse",
        keywords: "interface brief terse status ip up down",
        ocnos: Some("show ip interface brief"),
        juniper: Some("show interfaces terse"),
        cisco_xr: Some("show ipv4 interface brief"),
        cisco_ios: Some("show ip interface brief"),
        huawei: Some("display ip interface brief"),
        mikrotik: Some("/interface/print brief"),
        arista: Some("show ip interface brief"),
        linux: Some("ip -br addr"),
    },
    SpIntent {
        id: "intf.desc",
        protocol: "IFACE",
        title: "Interface Descriptions",
        keywords: "interface description label circuit",
        ocnos: Some("show interface description"),
        juniper: Some("show interfaces descriptions"),
        cisco_xr: Some("show interfaces description"),
        cisco_ios: Some("show interfaces description"),
        huawei: Some("display interface description"),
        mikrotik: Some("/interface/print"),
        arista: Some("show interfaces description"),
        linux: Some("ip -br link"),
    },
    SpIntent {
        id: "intf.optics",
        protocol: "IFACE",
        title: "Transceiver / Optics DOM (Rx/Tx Power)",
        keywords: "optics dom transceiver sfp qsfp rx tx power ddm",
        ocnos: Some("show interface transceiver detail"),
        juniper: Some("show interfaces diagnostics optics"),
        cisco_xr: Some("show controllers optics *"),
        cisco_ios: Some("show interfaces transceiver detail"),
        huawei: Some("display transceiver verbose"),
        mikrotik: Some("/interface/ethernet/monitor [find] once"),
        arista: Some("show interfaces transceiver dom"),
        linux: None,
    },
    SpIntent {
        id: "intf.errors",
        protocol: "IFACE",
        title: "Interface Errors / CRC Counters",
        keywords: "interface error crc fcs drop counter",
        ocnos: Some("show interface counters errors"),
        juniper: Some("show interfaces extensive | match \"Physical interface|error\""),
        cisco_xr: Some("show interfaces summary"),
        cisco_ios: Some("show interfaces counters errors"),
        huawei: Some("display interface brief | include Error"),
        mikrotik: Some("/interface/ethernet/print stats"),
        arista: Some("show interfaces counters errors"),
        linux: Some("ip -s link"),
    },
    SpIntent {
        id: "intf.lag",
        protocol: "IFACE",
        title: "LAG / Bundle / Port-Channel / Eth-Trunk",
        keywords: "lag lacp bundle ae port-channel eth-trunk",
        ocnos: Some("show etherchannel summary"),
        juniper: Some("show lacp interfaces"),
        cisco_xr: Some("show bundle brief"),
        cisco_ios: Some("show etherchannel summary"),
        huawei: Some("display eth-trunk"),
        mikrotik: Some("/interface/bonding/print detail"),
        arista: Some("show port-channel summary"),
        linux: Some("cat /proc/net/bonding/* 2>/dev/null || ip link show type bond"),
    },
    SpIntent {
        id: "intf.lldp",
        protocol: "IFACE",
        title: "LLDP Neighbors",
        keywords: "lldp cdp neighbor discovery topology",
        ocnos: Some("show lldp neighbors"),
        juniper: Some("show lldp neighbors"),
        cisco_xr: Some("show lldp neighbors"),
        cisco_ios: Some("show lldp neighbors"),
        huawei: Some("display lldp neighbor brief"),
        mikrotik: Some("/ip/neighbor/print"),
        arista: Some("show lldp neighbors"),
        linux: Some("lldpcli show neighbors"),
    },
    // --- System & Logs ---
    SpIntent {
        id: "sys.version",
        protocol: "SYS",
        title: "System Version & Uptime",
        keywords: "version uptime hardware model os",
        ocnos: Some("show version"),
        juniper: Some("show version"),
        cisco_xr: Some("show version"),
        cisco_ios: Some("show version"),
        huawei: Some("display version"),
        mikrotik: Some("/system/resource/print"),
        arista: Some("show version"),
        linux: Some("uname -a && uptime"),
    },
    SpIntent {
        id: "sys.alarms",
        protocol: "SYS",
        title: "Active System / Chassis Alarms",
        keywords: "alarm chassis system fault fan psu",
        ocnos: Some("show system-information"),
        juniper: Some("show system alarms"),
        cisco_xr: Some("show alarms brief system active"),
        cisco_ios: Some("show facility-alarm status"),
        huawei: Some("display alarm active"),
        mikrotik: Some("/system/health/print"),
        arista: Some("show system environment all"),
        linux: Some("systemctl --failed --no-pager"),
    },
    SpIntent {
        id: "sys.cpu",
        protocol: "SYS",
        title: "CPU & Memory Utilization",
        keywords: "cpu memory process routing-engine load",
        ocnos: Some("show processes cpu"),
        juniper: Some("show chassis routing-engine"),
        cisco_xr: Some("show processes cpu | utility head -n 20"),
        cisco_ios: Some("show processes cpu sorted | exclude 0.00"),
        huawei: Some("display cpu-usage"),
        mikrotik: Some("/system/resource/print"),
        arista: Some("show processes top once"),
        linux: Some("free -h && uptime"),
    },
    SpIntent {
        id: "sys.logs",
        protocol: "SYS",
        title: "Recent System Logs (Last 50)",
        keywords: "log syslog messages logbuffer tail",
        ocnos: Some("show logging | tail 50"),
        juniper: Some("show log messages | last 50"),
        cisco_xr: Some("show logging | utility tail -n 50"),
        cisco_ios: Some("show logging | last 50"),
        huawei: Some("display logbuffer | last 50"),
        mikrotik: Some("/log/print without-paging"),
        arista: Some("show logging last 50 lines"),
        linux: Some("journalctl -n 50 --no-pager 2>/dev/null || tail -n 50 /var/log/syslog"),
    },
    SpIntent {
        id: "sys.commit",
        protocol: "SYS",
        title: "Recent Config Commits / Rollback History",
        keywords: "commit rollback config history diff",
        ocnos: Some("show commit history"),
        juniper: Some("show system commit"),
        cisco_xr: Some("show configuration commit list"),
        cisco_ios: Some("show archive log config all"),
        huawei: Some("display configuration commit list"),
        mikrotik: None,
        arista: Some("show configuration sessions"),
        linux: None,
    },
];

pub fn find_intent(id: &str) -> Option<&'static SpIntent> {
    SP_INTENTS.iter().find(|i| i.id == id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PivotTokenKind {
    IpOrPrefix,
    Interface,
    MplsLabelOrSid,
    RdOrRt,
    VcId,
}

impl PivotTokenKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::IpOrPrefix => "IP / Prefix",
            Self::Interface => "Interface",
            Self::MplsLabelOrSid => "MPLS Label / SID",
            Self::RdOrRt => "RD / Route-Target",
            Self::VcId => "VC-ID / PW-ID",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PivotToken {
    pub kind: PivotTokenKind,
    pub value: String,
}

struct PivotRegexes {
    ipv4_or_prefix: Regex,
    iface: Regex,
    rd_rt: Regex,
    digits: Regex,
}

fn pivot_regexes() -> &'static PivotRegexes {
    static RE: OnceLock<PivotRegexes> = OnceLock::new();
    RE.get_or_init(|| PivotRegexes {
        ipv4_or_prefix: Regex::new(
            r"^(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}(?:/(?:3[0-2]|[12]?\d))?$",
        )
        .expect("pivot ipv4"),
        iface: Regex::new(
            r"^(?:TenGigabitEthernet|FortyGigE|HundredGigE|FourHundredGigE|TwentyFiveGigE|GigabitEthernet|FastEthernet|XGigabitEthernet|Bundle-Ether|Eth-Trunk|LoopBack|Loopback|Vlanif|Port-Channel|Ethernet|Management|100GE|40GE|25GE|10GE|XGE|GE|sfp-sfpplus|ether|vlan|bond|xe-|et-|ge-|fe-|ae|em|fxp|irb|lo|ce|xe|ge|po|Hu|FH|Fo|Te|Tw|BE|Gi|Fa|Eth|Po|ens|enp|eno|eth|tun|wg)\d+(?:[/:.-]\d+)*$",
        )
        .expect("pivot iface"),
        rd_rt: Regex::new(r"^(?:\d{1,10}|\d{1,3}(?:\.\d{1,3}){3}):\d{1,10}$").expect("pivot rd_rt"),
        digits: Regex::new(r"^\d{1,7}$").expect("pivot digits"),
    })
}

/// Detect whether a selected terminal snippet is an actionable SP token for right-click pivoting.
pub fn detect_pivot_token(selected: &str) -> Option<PivotToken> {
    let trimmed = selected
        .trim()
        .trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\''));
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    let re = pivot_regexes();
    if re.ipv4_or_prefix.is_match(trimmed) {
        return Some(PivotToken {
            kind: PivotTokenKind::IpOrPrefix,
            value: trimmed.to_string(),
        });
    }
    if re.rd_rt.is_match(trimmed) {
        return Some(PivotToken {
            kind: PivotTokenKind::RdOrRt,
            value: trimmed.to_string(),
        });
    }
    if re.iface.is_match(trimmed) {
        return Some(PivotToken {
            kind: PivotTokenKind::Interface,
            value: trimmed.to_string(),
        });
    }
    if re.digits.is_match(trimmed) {
        if let Ok(n) = trimmed.parse::<u32>() {
            if (16..=1_048_575).contains(&n) {
                return Some(PivotToken {
                    kind: PivotTokenKind::MplsLabelOrSid,
                    value: trimmed.to_string(),
                });
            }
            if n > 0 {
                return Some(PivotToken {
                    kind: PivotTokenKind::VcId,
                    value: trimmed.to_string(),
                });
            }
        }
    }
    None
}

/// Generate vendor-translated SP diagnostic commands for a detected pivot token.
pub fn pivot_commands(token: &PivotToken, vendor: SpVendor) -> Vec<(String, String)> {
    let v = &token.value;
    let host_only = v.split('/').next().unwrap_or(v);
    let mut out = Vec::new();
    match token.kind {
        PivotTokenKind::IpOrPrefix => {
            let push = |out: &mut Vec<(String, String)>, lbl: &str, cmd: String| {
                out.push((lbl.to_string(), cmd));
            };
            match vendor {
                SpVendor::OcNos => {
                    push(&mut out, "Show Route", format!("show ip route {v}"));
                    push(
                        &mut out,
                        "BGP Neighbor",
                        format!("show bgp neighbors {host_only}"),
                    );
                    push(
                        &mut out,
                        "BGP Received",
                        format!("show bgp ipv4 unicast neighbors {host_only} received-routes"),
                    );
                    push(
                        &mut out,
                        "BGP Advertised",
                        format!("show bgp ipv4 unicast neighbors {host_only} advertised-routes"),
                    );
                    push(&mut out, "BGP Prefix", format!("show bgp ipv4 unicast {v}"));
                    push(
                        &mut out,
                        "BFD Session",
                        format!("show bfd sessions | include {host_only}"),
                    );
                    push(
                        &mut out,
                        "MPLS / LDP Binding",
                        format!("show mpls forwarding-table | include {host_only}"),
                    );
                    push(&mut out, "Ping", format!("ping {host_only}"));
                }
                SpVendor::Juniper | SpVendor::Generic => {
                    push(&mut out, "Show Route", format!("show route {v} detail"));
                    push(
                        &mut out,
                        "BGP Neighbor",
                        format!("show bgp neighbor {host_only}"),
                    );
                    push(
                        &mut out,
                        "BGP Received",
                        format!("show route receive-protocol bgp {host_only}"),
                    );
                    push(
                        &mut out,
                        "BGP Advertised",
                        format!("show route advertising-protocol bgp {host_only}"),
                    );
                    push(
                        &mut out,
                        "BFD Session",
                        format!("show bfd session address {host_only} extensive"),
                    );
                    push(
                        &mut out,
                        "LDP Binding",
                        format!("show ldp database | match {host_only}"),
                    );
                    push(
                        &mut out,
                        "MPLS / inet.3",
                        format!("show route table inet.3 {v}"),
                    );
                    push(
                        &mut out,
                        "Ping (count 5)",
                        format!("ping {host_only} count 5"),
                    );
                }
                SpVendor::CiscoXr => {
                    push(&mut out, "Show Route", format!("show route {v}"));
                    push(
                        &mut out,
                        "BGP Neighbor",
                        format!("show bgp neighbors {host_only}"),
                    );
                    push(
                        &mut out,
                        "BGP Received",
                        format!("show bgp ipv4 unicast neighbors {host_only} routes"),
                    );
                    push(
                        &mut out,
                        "BGP Advertised",
                        format!("show bgp ipv4 unicast neighbors {host_only} advertised-routes"),
                    );
                    push(&mut out, "BGP Prefix", format!("show bgp ipv4 unicast {v}"));
                    push(
                        &mut out,
                        "BFD Session",
                        format!("show bfd session destination {host_only} detail"),
                    );
                    push(
                        &mut out,
                        "MPLS Forwarding",
                        format!("show mpls forwarding prefix {host_only}/32"),
                    );
                    push(&mut out, "Ping", format!("ping {host_only} count 5"));
                }
                SpVendor::CiscoIos | SpVendor::Arista => {
                    push(&mut out, "Show Route", format!("show ip route {v}"));
                    push(
                        &mut out,
                        "BGP Neighbor",
                        format!("show bgp neighbors {host_only}"),
                    );
                    push(
                        &mut out,
                        "BGP Received",
                        format!("show bgp ipv4 unicast neighbors {host_only} routes"),
                    );
                    push(
                        &mut out,
                        "BGP Advertised",
                        format!("show bgp ipv4 unicast neighbors {host_only} advertised-routes"),
                    );
                    push(&mut out, "BGP Prefix", format!("show bgp ipv4 unicast {v}"));
                    push(
                        &mut out,
                        "BFD Session",
                        format!("show bfd neighbors | include {host_only}"),
                    );
                    push(
                        &mut out,
                        "MPLS Forwarding",
                        format!("show mpls forwarding-table {host_only}"),
                    );
                    push(&mut out, "Ping", format!("ping {host_only} repeat 5"));
                }
                SpVendor::Huawei => {
                    push(
                        &mut out,
                        "Show Route",
                        format!("display ip routing-table {v} verbose"),
                    );
                    push(
                        &mut out,
                        "BGP Peer",
                        format!("display bgp peer {host_only} verbose"),
                    );
                    push(
                        &mut out,
                        "BGP Received",
                        format!("display bgp routing-table peer {host_only} received-routes"),
                    );
                    push(
                        &mut out,
                        "BGP Advertised",
                        format!("display bgp routing-table peer {host_only} advertised-routes"),
                    );
                    push(
                        &mut out,
                        "BGP Prefix",
                        format!("display bgp routing-table {v}"),
                    );
                    push(
                        &mut out,
                        "BFD Session",
                        format!("display bfd session peer-ip {host_only} verbose"),
                    );
                    push(
                        &mut out,
                        "MPLS LSP",
                        format!("display mpls lsp | include {host_only}"),
                    );
                    push(&mut out, "Ping", format!("ping -c 5 {host_only}"));
                }
                SpVendor::Mikrotik => {
                    push(
                        &mut out,
                        "Show Route",
                        format!("/ip/route/print where dst-address={v}"),
                    );
                    push(
                        &mut out,
                        "BGP Session",
                        format!("/routing/bgp/session/print where remote.address={host_only}"),
                    );
                    push(
                        &mut out,
                        "BFD Session",
                        format!("/routing/bfd/session/print where remote-address={host_only}"),
                    );
                    push(&mut out, "Ping", format!("/ping {host_only} count=5"));
                }
                SpVendor::Linux => {
                    push(
                        &mut out,
                        "IP Route Get",
                        format!("ip route get {host_only}"),
                    );
                    push(&mut out, "Ping (5)", format!("ping -c 5 {host_only}"));
                    push(&mut out, "Traceroute", format!("traceroute -n {host_only}"));
                }
            }
        }
        PivotTokenKind::Interface => {
            let push = |out: &mut Vec<(String, String)>, lbl: &str, cmd: String| {
                out.push((lbl.to_string(), cmd));
            };
            match vendor {
                SpVendor::OcNos => {
                    push(
                        &mut out,
                        "Optics / DOM",
                        format!("show interface {v} transceiver detail"),
                    );
                    push(&mut out, "Status & Errors", format!("show interface {v}"));
                    push(
                        &mut out,
                        "IS-IS Adjacency",
                        format!("show isis neighbor | include {v}"),
                    );
                    push(
                        &mut out,
                        "OSPF Neighbor",
                        format!("show ip ospf neighbor | include {v}"),
                    );
                    push(
                        &mut out,
                        "BFD on Interface",
                        format!("show bfd sessions | include {v}"),
                    );
                    push(
                        &mut out,
                        "Running Config",
                        format!("show running-config interface {v}"),
                    );
                }
                SpVendor::Juniper | SpVendor::Generic => {
                    let phys = v.split('.').next().unwrap_or(v);
                    push(
                        &mut out,
                        "Optics / DOM",
                        format!("show interfaces diagnostics optics {phys}"),
                    );
                    push(
                        &mut out,
                        "Status & Errors",
                        format!("show interfaces {v} extensive"),
                    );
                    push(
                        &mut out,
                        "IS-IS Adjacency",
                        format!("show isis adjacency interface {v} detail"),
                    );
                    push(
                        &mut out,
                        "OSPF Neighbor",
                        format!("show ospf neighbor interface {v} detail"),
                    );
                    push(
                        &mut out,
                        "BFD on Interface",
                        format!("show bfd session interface {v} extensive"),
                    );
                    push(
                        &mut out,
                        "L2circuit on Intf",
                        format!("show l2circuit connections interface {v} extensive"),
                    );
                    push(
                        &mut out,
                        "Config",
                        format!("show configuration interfaces {phys} | display set"),
                    );
                }
                SpVendor::CiscoXr => {
                    push(&mut out, "Status & Errors", format!("show interfaces {v}"));
                    push(
                        &mut out,
                        "IS-IS Neighbor",
                        format!("show isis neighbors | include {v}"),
                    );
                    push(&mut out, "OSPF Neighbor", format!("show ospf neighbor {v}"));
                    push(
                        &mut out,
                        "BFD on Interface",
                        format!("show bfd session interface {v} detail"),
                    );
                    push(
                        &mut out,
                        "L2VPN on Intf",
                        format!("show l2vpn xconnect interface {v}"),
                    );
                    push(
                        &mut out,
                        "Running Config",
                        format!("show running-config interface {v}"),
                    );
                }
                SpVendor::CiscoIos | SpVendor::Arista => {
                    push(
                        &mut out,
                        "Optics / DOM",
                        format!("show interfaces {v} transceiver detail"),
                    );
                    push(&mut out, "Status & Errors", format!("show interfaces {v}"));
                    push(
                        &mut out,
                        "OSPF / IS-IS",
                        format!("show ip ospf interface {v}"),
                    );
                    push(
                        &mut out,
                        "BFD on Interface",
                        format!("show bfd neighbors | include {v}"),
                    );
                    push(
                        &mut out,
                        "Running Config",
                        format!("show running-config interface {v}"),
                    );
                }
                SpVendor::Huawei => {
                    push(
                        &mut out,
                        "Optics / DOM",
                        format!("display transceiver interface {v} verbose"),
                    );
                    push(
                        &mut out,
                        "Status & Errors",
                        format!("display interface {v}"),
                    );
                    push(
                        &mut out,
                        "IS-IS Peer",
                        format!("display isis peer | include {v}"),
                    );
                    push(
                        &mut out,
                        "OSPF Peer",
                        format!("display ospf peer brief | include {v}"),
                    );
                    push(
                        &mut out,
                        "L2VC on Intf",
                        format!("display mpls l2vc interface {v}"),
                    );
                    push(
                        &mut out,
                        "Current Config",
                        format!("display current-configuration interface {v}"),
                    );
                }
                SpVendor::Mikrotik => {
                    push(
                        &mut out,
                        "Monitor Once",
                        format!("/interface/ethernet/monitor {v} once"),
                    );
                    push(
                        &mut out,
                        "Stats",
                        format!("/interface/print stats where name={v}"),
                    );
                }
                SpVendor::Linux => {
                    push(&mut out, "Link Stats", format!("ip -s link show {v}"));
                    push(&mut out, "Ethtool DOM", format!("ethtool -m {v}"));
                }
            }
        }
        PivotTokenKind::MplsLabelOrSid => match vendor {
            SpVendor::OcNos | SpVendor::CiscoIos => {
                out.push((
                    "MPLS LFIB Lookup".into(),
                    format!("show mpls forwarding-table labels {v}"),
                ));
                out.push((
                    "L2VPN VC-ID Lookup".into(),
                    format!("show mpls l2-circuit | include {v}"),
                ));
            }
            SpVendor::Juniper | SpVendor::Generic => {
                out.push((
                    "MPLS Label (mpls.0)".into(),
                    format!("show route table mpls.0 label {v} detail"),
                ));
                out.push((
                    "L2circuit Match".into(),
                    format!("show l2circuit connections | match {v}"),
                ));
            }
            SpVendor::CiscoXr => {
                out.push((
                    "MPLS Forwarding Label".into(),
                    format!("show mpls forwarding labels {v} detail"),
                ));
                out.push((
                    "L2VPN Xconnect Match".into(),
                    format!("show l2vpn xconnect | include {v}"),
                ));
            }
            SpVendor::Huawei => {
                out.push((
                    "MPLS LSP Label".into(),
                    format!("display mpls lsp | include {v}"),
                ));
                out.push((
                    "L2VC ID Detail".into(),
                    format!("display mpls l2vc {v} verbose"),
                ));
            }
            SpVendor::Arista => {
                out.push((
                    "MPLS LFIB Label".into(),
                    format!("show mpls lfib route {v}"),
                ));
            }
            SpVendor::Mikrotik => {
                out.push((
                    "MPLS Forwarding".into(),
                    format!("/mpls/forwarding-table/print where in-label={v}"),
                ));
            }
            SpVendor::Linux => {}
        },
        PivotTokenKind::RdOrRt => match vendor {
            SpVendor::OcNos => {
                out.push((
                    "VPNv4 Route by RD/RT".into(),
                    format!("show bgp vpnv4 unicast | include {v}"),
                ));
                out.push((
                    "VRF Detail Match".into(),
                    format!("show ip vrf detail | include {v}"),
                ));
            }
            SpVendor::Juniper | SpVendor::Generic => {
                out.push((
                    "L3VPN Route by RD/RT".into(),
                    format!("show route table bgp.l3vpn.0 match-prefix {v}:*"),
                ));
                out.push((
                    "Route-Target Community".into(),
                    format!("show route community target:{v}"),
                ));
                out.push((
                    "Route Instance Match".into(),
                    format!("show route instance detail | match {v}"),
                ));
            }
            SpVendor::CiscoXr => {
                out.push((
                    "BGP VPNv4 RD".into(),
                    format!("show bgp vpnv4 unicast rd {v}"),
                ));
                out.push((
                    "VRF Detail Match".into(),
                    format!("show vrf all detail | include {v}"),
                ));
            }
            SpVendor::CiscoIos | SpVendor::Arista => {
                out.push((
                    "BGP VPNv4 RD".into(),
                    format!("show bgp vpnv4 unicast rd {v}"),
                ));
                out.push((
                    "VRF Detail Match".into(),
                    format!("show vrf detail | include {v}"),
                ));
            }
            SpVendor::Huawei => {
                out.push((
                    "VPNv4 RD Match".into(),
                    format!("display bgp vpnv4 all routing-table | include {v}"),
                ));
                out.push((
                    "VPN-Instance Match".into(),
                    format!("display ip vpn-instance verbose | include {v}"),
                ));
            }
            _ => {}
        },
        PivotTokenKind::VcId => match vendor {
            SpVendor::OcNos => out.push((
                "L2-Circuit VC Detail".into(),
                format!("show mpls l2-circuit | include {v}"),
            )),
            SpVendor::Juniper | SpVendor::Generic => {
                out.push((
                    "L2circuit Match".into(),
                    format!("show l2circuit connections | match {v}"),
                ));
            }
            SpVendor::CiscoXr => out.push((
                "L2VPN Xconnect Match".into(),
                format!("show l2vpn xconnect | include {v}"),
            )),
            SpVendor::CiscoIos => out.push((
                "L2Transport VC".into(),
                format!("show mpls l2transport vc {v} detail"),
            )),
            SpVendor::Huawei => out.push((
                "MPLS L2VC Detail".into(),
                format!("display mpls l2vc {v} verbose"),
            )),
            _ => {}
        },
    }
    out
}

fn anomaly_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:admin[-_ ]?down|vc-dn|exstart|exchange|mtu mismatch|err-disabled|unusable|no label|dampened|suppressed|crc|fcs|flapping|bgp_io_error|bfd_session_down|ospf_nbr_down|ldp_nbr_down|timed out|connection refused|authentication failed|failed|idle|active|down)\b",
        )
        .expect("anomaly regex")
    })
}

/// Count SP protocol anomalies / error tokens in a router CLI output (ignoring `Down peers: 0`).
pub fn count_sp_anomalies(output: &str) -> usize {
    let mut count = 0usize;
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("down peers: 0")
            || lower.contains("0 down")
            || lower.contains("0 input errors")
            || lower.contains("0 crc")
        {
            continue;
        }
        count += anomaly_regex().find_iter(line).count();
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_core_sp_intents_across_all_major_vendors() {
        let bgp = find_intent("bgp.summary").unwrap();
        assert_eq!(bgp.translate(SpVendor::OcNos), Some("show bgp summary"));
        assert_eq!(bgp.translate(SpVendor::Juniper), Some("show bgp summary"));
        assert_eq!(
            bgp.translate(SpVendor::CiscoXr),
            Some("show bgp ipv4 unicast summary")
        );
        assert_eq!(bgp.translate(SpVendor::Huawei), Some("display bgp peer"));
        assert_eq!(
            bgp.translate(SpVendor::Mikrotik),
            Some("/routing/bgp/session/print")
        );
        assert_eq!(bgp.translate(SpVendor::Arista), Some("show bgp summary"));

        let l2 = find_intent("l2vpn.summary").unwrap();
        assert_eq!(l2.translate(SpVendor::OcNos), Some("show mpls l2-circuit"));
        assert_eq!(
            l2.translate(SpVendor::Juniper),
            Some("show l2circuit connections")
        );
        assert_eq!(l2.translate(SpVendor::Huawei), Some("display mpls l2vc"));

        let sr = find_intent("sr.prefix_sid").unwrap();
        assert!(sr.translate(SpVendor::OcNos).is_some());
        assert!(sr.translate(SpVendor::Juniper).is_some());
        assert!(sr.translate(SpVendor::CiscoXr).is_some());
        assert!(sr.translate(SpVendor::Huawei).is_some());
        assert!(SP_INTENTS.len() >= 45);
    }

    #[test]
    fn detects_pivot_tokens_and_generates_vendor_commands() {
        let ip = detect_pivot_token("10.255.0.1,").unwrap();
        assert_eq!(ip.kind, PivotTokenKind::IpOrPrefix);
        assert_eq!(ip.value, "10.255.0.1");
        let cmds = pivot_commands(&ip, SpVendor::Huawei);
        assert!(cmds
            .iter()
            .any(|(_, c)| c == "display bgp peer 10.255.0.1 verbose"));

        let ocnos_if = detect_pivot_token("ce0/1").unwrap();
        assert_eq!(ocnos_if.kind, PivotTokenKind::Interface);
        let ocnos_cmds = pivot_commands(&ocnos_if, SpVendor::OcNos);
        assert!(ocnos_cmds
            .iter()
            .any(|(_, c)| c.contains("transceiver detail")));

        let hw_if = detect_pivot_token("100GE1/0/1").unwrap();
        assert_eq!(hw_if.kind, PivotTokenKind::Interface);

        let lbl = detect_pivot_token("299808").unwrap();
        assert_eq!(lbl.kind, PivotTokenKind::MplsLabelOrSid);
        assert!(pivot_commands(&lbl, SpVendor::Juniper)
            .iter()
            .any(|(_, c)| c.contains("mpls.0 label 299808")));

        let rt = detect_pivot_token("65001:100").unwrap();
        assert_eq!(rt.kind, PivotTokenKind::RdOrRt);
    }

    #[test]
    fn counts_sp_anomalies_without_false_positive_on_zero_down() {
        let healthy = "Groups: 4 Peers: 12 Down peers: 0\n0 input errors, 0 CRC\n";
        assert_eq!(count_sp_anomalies(healthy), 0);
        let broken = "10.0.0.2  65001  Idle\nvc-id 100  VC-Dn  MTU mismatch\n";
        assert!(count_sp_anomalies(broken) >= 3);
    }
}
