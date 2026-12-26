use super::traits::{SwitchVendor, VendorError};
use crate::config::RuntimeConfig;
use crate::models::{
    ConfigResult, MacTableEntry, MirrorDirection, Port, PortMirror, PortMode, PortStatusEntry, SnmpAccess, SnmpCommunity,
    SnmpConfig, SnmpTrapReceiver, SpeedDuplex, StateDiff, SwitchConfig, SwitchState, TrapType,
    Vlan, VlanIpConfig, ConnectionType,
};
use crate::ssh::{ConnectionClient, SerialClient, SshClient};
use async_trait::async_trait;
use tracing::{debug, info, trace, warn};

pub struct FortiswitchSwitch {
    /// Hostname the device reported on the last `get system status`.
    device_hostname: Option<String>,
    config: SwitchConfig,
    runtime_config: RuntimeConfig,
    client: Option<ConnectionClient>,
    enforce_port_config: bool,
    current_state: Option<SwitchState>,
    /// Community name -> numeric `edit <N>` index, from the most recent
    /// `parse_current_state`. FortiOS's `config system snmp community` is
    /// index-based; a community's name is just a `set name` field inside
    /// the entry, not something `delete` accepts. Confirmed on real
    /// hardware: `delete <name>` is silently a no-op — the community is
    /// still there on the next read. `apply_snmp_diff` needs this to issue
    /// `delete <index>` instead.
    snmp_community_indices: std::collections::HashMap<String, u16>,
    /// Whether `config system snmp sysinfo` has `status enable`, from the
    /// most recent `parse_current_state` (`None` = not read yet).
    snmp_sysinfo_enabled: Option<bool>,
    /// The interface (or secondary address) that owns the management IP and
    /// its `allowaccess` list, from the most recent `parse_current_state`.
    /// SNMP queries to an address are only answered when `snmp` is in that
    /// address's `allowaccess` (confirmed on FortiSwitch 108F-POE 7.2.8: with
    /// `snmp` only on the primary interface, queries to a secondary address
    /// get no answer).
    mgmt_access: Option<MgmtAccess>,
}

/// An interface address that can carry management traffic, and what it allows.
#[derive(Debug, Clone, PartialEq)]
struct MgmtAccess {
    interface: String,
    /// `Some(n)` when the address is `config secondaryip` entry `n`.
    secondary_index: Option<u32>,
    allowaccess: Vec<String>,
}

/// Most communities a FortiSwitch holds (FortiSwitchOS 7.x administration
/// guide, SNMP chapter).
const MAX_SNMP_COMMUNITIES: usize = 3;

/// Raw `show` output for every FortiOS CLI block `parse_current_state` reads.
struct FortiSwitchConfigBlocks {
    system_interface: String,
    switch_vlan: String,
    switch_interface: String,
    physical_port: String,
    switch_mirror: String,
    snmp_community: String,
    snmp_sysinfo: String,
    /// `get system interface`: includes DHCP-leased addresses.
    interface_addresses: String,
}

/// A VLAN's Layer-3 interface details, when it has one (see `parse_svi_details`).
#[derive(Debug, Clone, Default, PartialEq)]
struct SviDetails {
    ip_config: VlanIpConfig,
    description: Option<String>,
}

/// One port's VLAN membership, from `config switch interface` (see
/// `parse_switch_interface_ports`).
#[derive(Debug, Clone, Default, PartialEq)]
struct PortInterfaceInfo {
    description: Option<String>,
    native_vlan: Option<u16>,
    allowed_vlans: Vec<u16>,
}

/// One port's physical properties, from `config switch physical-port` (see
/// `parse_physical_ports`). Each field is `None` when its `set` line simply
/// never appears in the output — confirmed on real hardware (FortiSwitch
/// 124F-FPOE): FortiOS's `show` only prints settings that differ from the
/// device's own default, so "not mentioned" means "at whatever this
/// switch's default is", not "off". `build_ports` resolves each `None` to
/// that default rather than to a fixed fallback.
#[derive(Debug, Clone, Default, PartialEq)]
struct PhysicalPortInfo {
    enabled: Option<bool>,
    poe_enabled: Option<bool>,
    speed_duplex: Option<SpeedDuplex>,
}

/// Description the tool itself writes on the management VLAN's interface. It
/// marks the interface as managed by us, not something a user configured, so
/// it must never show up as a difference against a config with no description.
const MANAGEMENT_VLAN_DESCRIPTION: &str = "Management VLAN with allowaccess";

/// Services allowed on the management VLAN's interface.
const MANAGEMENT_ALLOWACCESS: &str = "ping https ssh snmp";

/// The description to compare against the desired config: what the device
/// reports, except for the tool's own management marker.
fn vlan_description_from_device(device: Option<&str>, desired: Option<&str>) -> Option<String> {
    device
        .filter(|d| *d != MANAGEMENT_VLAN_DESCRIPTION)
        .or(desired)
        .map(str::to_string)
}

impl FortiswitchSwitch {
    pub fn new(mut config: SwitchConfig, runtime_config: RuntimeConfig, enforce_port_config: bool) -> Self {
        // `auto` in an SNMP allowed_hosts list means "the address this host
        // reaches the switch from"; turn it into that address now so the diff
        // and the commands see a concrete manager. If it can't be resolved it
        // stays `auto` and the SNMP apply fails with a clear error.
        if let Err(e) = crate::allowed_hosts::resolve_auto_hosts(&mut config) {
            warn!("{:#}", e);
        }
        crate::allowed_hosts::make_unrestricted_communities_explicit(&mut config);
        Self {
            device_hostname: None,
            config,
            runtime_config,
            client: None,
            enforce_port_config,
            current_state: None,
            snmp_community_indices: std::collections::HashMap::new(),
            snmp_sysinfo_enabled: None,
            mgmt_access: None,
        }
    }

    /// `config system snmp sysinfo` is enabled when it lists `set status enable`
    /// (FortiOS `show` omits defaults, and the default is disabled).
    fn parse_snmp_sysinfo_enabled(lines: &[&str]) -> bool {
        let mut in_block = false;
        for line in lines {
            let trimmed = line.trim();
            if trimmed == "config system snmp sysinfo" {
                in_block = true;
            } else if in_block && trimmed == "end" {
                return false;
            } else if in_block && trimmed == "set status enable" {
                return true;
            }
        }
        false
    }

    /// Find the interface address equal to `management_ip` in `show system
    /// interface` output: a primary `set ip <addr> <mask>` or a
    /// `config secondaryip` entry. `None` when no configured address matches
    /// (e.g. a DHCP-assigned primary, which `show` doesn't print).
    fn parse_mgmt_access(lines: &[&str], management_ip: &str) -> Option<MgmtAccess> {
        let mut interface: Option<String> = None;
        let mut primary_access: Vec<String> = Vec::new();
        let mut primary_matches = false;
        let mut in_secondary = false;
        let mut secondary_index: Option<u32> = None;
        let mut secondary_access: Vec<String> = Vec::new();
        let mut secondary_matches = false;
        let mut found_secondary: Option<MgmtAccess> = None;

        let address_of = |rest: &str| rest.split_whitespace().next().map(str::to_string);

        for line in lines {
            let trimmed = line.trim();
            if let Some(name) = trimmed.strip_prefix("edit ") {
                if in_secondary {
                    secondary_index = name.trim().parse().ok();
                    secondary_access.clear();
                    secondary_matches = false;
                } else {
                    interface = Some(name.trim().trim_matches('"').to_string());
                    primary_access.clear();
                    primary_matches = false;
                    found_secondary = None;
                }
            } else if trimmed == "config secondaryip" {
                in_secondary = true;
            } else if trimmed == "next" {
                if in_secondary && secondary_matches {
                    if let Some(name) = &interface {
                        found_secondary = Some(MgmtAccess {
                            interface: name.clone(),
                            secondary_index,
                            allowaccess: secondary_access.clone(),
                        });
                    }
                } else if !in_secondary && primary_matches {
                    // `next` closes the interface; its secondary block (if any) is already done.
                    return found_secondary.take().or_else(|| {
                        interface.clone().map(|name| MgmtAccess {
                            interface: name,
                            secondary_index: None,
                            allowaccess: primary_access.clone(),
                        })
                    });
                } else if !in_secondary {
                    if let Some(found) = found_secondary.take() {
                        return Some(found);
                    }
                }
            } else if trimmed == "end" {
                in_secondary = false;
            } else if let Some(rest) = trimmed.strip_prefix("set ip ") {
                if address_of(rest).as_deref() == Some(management_ip) {
                    if in_secondary {
                        secondary_matches = true;
                    } else {
                        primary_matches = true;
                    }
                }
            } else if let Some(rest) = trimmed.strip_prefix("set allowaccess ") {
                let tokens: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                if in_secondary {
                    secondary_access = tokens;
                } else {
                    primary_access = tokens;
                }
            }
        }
        None
    }

    /// `get system interface` -> each interface's current address. Unlike
    /// `show system interface` this includes addresses a DHCP client was
    /// given (printed as `ip: <addr> <mask>`; `0.0.0.0` when unset).
    fn parse_interface_addresses(lines: &[&str]) -> std::collections::HashMap<String, String> {
        let mut addresses = std::collections::HashMap::new();
        for line in lines {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let after = |key: &str| tokens.iter().position(|t| *t == key).and_then(|i| tokens.get(i + 1)).map(|v| (*v).to_string());
            if let (Some(name), Some(ip)) = (after("name:"), after("ip:")) {
                addresses.insert(name, ip);
            }
        }
        addresses
    }

    /// The management IP's interface: by a configured `set ip` (primary or
    /// secondary) when there is one, otherwise by whichever interface was
    /// leased that address. `None` when neither knows it, or when a leasing
    /// interface's `allowaccess` isn't printed (a default we can't append to
    /// without risking dropping it).
    fn resolve_mgmt_access(
        show_lines: &[&str],
        leases: &std::collections::HashMap<String, String>,
        management_ip: &str,
    ) -> Option<MgmtAccess> {
        if let Some(found) = Self::parse_mgmt_access(show_lines, management_ip) {
            return Some(found);
        }
        if management_ip.is_empty() || management_ip == "0.0.0.0" {
            return None;
        }
        let owner = leases.iter().find(|(_, ip)| ip.as_str() == management_ip).map(|(name, _)| name.clone())?;
        let allowaccess = Self::interface_allowaccess(show_lines, &owner)?;
        Some(MgmtAccess { interface: owner, secondary_index: None, allowaccess })
    }

    /// The primary `set allowaccess` list of one interface, if it is printed.
    fn interface_allowaccess(lines: &[&str], interface: &str) -> Option<Vec<String>> {
        let mut in_target = false;
        let mut in_secondary = false;
        for line in lines {
            let trimmed = line.trim();
            if let Some(name) = trimmed.strip_prefix("edit ") {
                if !in_secondary {
                    in_target = name.trim().trim_matches('"') == interface;
                }
            } else if trimmed == "config secondaryip" {
                in_secondary = true;
            } else if trimmed == "end" {
                in_secondary = false;
            } else if in_target && !in_secondary {
                if let Some(rest) = trimmed.strip_prefix("set allowaccess ") {
                    return Some(rest.split_whitespace().map(str::to_string).collect());
                }
            }
        }
        None
    }

    /// Commands that make sure SNMP queries to the management IP are
    /// answered: sysinfo on, and `snmp` added to (never replacing) the
    /// `allowaccess` of the address that owns the management IP.
    fn snmp_prerequisite_commands(sysinfo_enabled: Option<bool>, access: &Option<MgmtAccess>) -> Vec<String> {
        let mut commands = Vec::new();
        if sysinfo_enabled != Some(true) {
            commands.extend(["config system snmp sysinfo", "set status enable", "end"].map(String::from));
        }
        if let Some(access) = access {
            if !access.allowaccess.iter().any(|a| a == "snmp") {
                let mut allow = access.allowaccess.clone();
                allow.push("snmp".to_string());
                commands.push("config system interface".to_string());
                commands.push(format!("edit \"{}\"", access.interface));
                if let Some(index) = access.secondary_index {
                    commands.push("config secondaryip".to_string());
                    commands.push(format!("edit {}", index));
                }
                commands.push(format!("set allowaccess {}", allow.join(" ")));
                commands.push("next".to_string());
                if access.secondary_index.is_some() {
                    commands.push("end".to_string());
                    commands.push("next".to_string());
                }
                commands.push("end".to_string());
            }
        }
        commands
    }

    /// Lowest community index from 100 up that is not taken. (Entries added by
    /// this service live at 100+; indices below that belong to the factory
    /// config or to people.)
    fn free_snmp_index(occupied: &std::collections::HashSet<u32>) -> u32 {
        (100u32..).find(|i| !occupied.contains(i)).expect("an unused index exists")
    }

    /// `set trap-... disable` + the `config hosts` table for a community with
    /// `allowed_hosts`; empty for one without. (Hosts are checked up front by
    /// `check_snmp_limits`; a failure here is logged, not swallowed silently.)
    fn snmp_allowed_hosts_commands(community: &SnmpCommunity) -> Vec<String> {
        if community.allowed_hosts.is_empty() {
            return Vec::new();
        }
        match Self::snmp_community_block(0, community) {
            Ok(block) => {
                // The part of the block after the shared query settings.
                let start = block.iter().position(|c| c == "set trap-v1-status disable").unwrap_or(block.len());
                let end = block.len().saturating_sub(1); // drop the closing `next`
                block[start..end].to_vec()
            }
            Err(e) => {
                warn!("Skipping allowed_hosts for an SNMP community: {}", e);
                Vec::new()
            }
        }
    }

    /// The checks that don't depend on switch state: how many communities
    /// fit, and that every manager list is something this CLI can express.
    fn check_snmp_limits(snmp: &SnmpConfig) -> Result<(), VendorError> {
        if snmp.communities.len() > MAX_SNMP_COMMUNITIES {
            return Err(VendorError::ValidationError(format!(
                "FortiSwitch holds at most {} SNMP communities, {} are configured (counting any the service adds itself)",
                MAX_SNMP_COMMUNITIES,
                snmp.communities.len()
            )));
        }
        for community in &snmp.communities {
            Self::snmp_community_block(0, community)?;
        }
        Ok(())
    }

    /// `snmp` can't be reached on an address we couldn't identify: say so
    /// instead of silently leaving SNMP unanswered.
    fn warn_if_mgmt_access_unknown(&self) {
        if self.mgmt_access.is_none() {
            warn!(
                "Cannot tell which interface owns {}: make sure 'snmp' is in its allowaccess, or SNMP queries get no answer",
                self.config.management_ip()
            );
        }
    }

    /// One `edit <index> ... next` entry for a community. A community with
    /// `allowed_hosts` lists them in `config hosts` (which restricts who may
    /// query it — confirmed on FortiSwitch 108F-POE 7.2.8) and sends no
    /// traps, because the same table also holds trap receivers; without
    /// `allowed_hosts` it keeps this service's original trap defaults.
    fn snmp_community_block(index: u32, community: &SnmpCommunity) -> Result<Vec<String>, VendorError> {
        let hosts: Vec<(String, String)> = community
            .allowed_hosts
            .iter()
            .map(|h| crate::allowed_hosts::host_to_fortios(h).map_err(|e| VendorError::ValidationError(e.to_string())))
            .collect::<Result<_, _>>()?;
        let traps = if hosts.is_empty() { "enable" } else { "disable" };

        let mut block = vec![
            format!("edit {}", index),
            format!("set name \"{}\"", community.name),
            "set status enable".to_string(),
            "set query-v1-status enable".to_string(),
            "set query-v2c-status enable".to_string(),
            format!("set trap-v1-status {}", traps),
            format!("set trap-v2c-status {}", traps),
        ];
        if !hosts.is_empty() {
            block.push("config hosts".to_string());
            for (n, (addr, mask)) in hosts.iter().enumerate() {
                block.push(format!("edit {}", n + 1));
                block.push(format!("set ip {} {}", addr, mask));
                block.push("next".to_string());
            }
            block.push("end".to_string());
        }
        block.push("next".to_string());
        Ok(block)
    }

    /// FortiSwitch SNMP is read-only, so a community's access level can't be
    /// read back. Parsed communities adopt the desired access for the same
    /// name; otherwise the diff would see a difference after every apply.
    fn adopt_desired_access(parsed: &mut SnmpConfig, desired: &SnmpConfig) {
        for community in &mut parsed.communities {
            if let Some(wanted) = desired.communities.iter().find(|d| d.name == community.name) {
                community.access = wanted.access;
            }
        }
    }

    /// The `Hostname: <name>` line of `get system status`.
    fn parse_status_hostname(output: &str) -> Option<String> {
        regex::Regex::new(r"(?m)^Hostname:\s*(\S+)")
            .ok()?
            .captures(output)
            .map(|c| c[1].to_string())
    }

    /// The hostname to report in the switch state: the device's own, except
    /// that a configured name FortiOS would refuse counts as already in place,
    /// so every apply does not see a difference it can never fix.
    fn state_hostname(on_device: Option<String>, wanted: Option<&str>) -> Option<String> {
        match (on_device, wanted) {
            (Some(_), Some(wanted)) if Self::generate_hostname_commands(wanted).is_none() => {
                warn!(
                    "Hostname {:?} is not a valid FortiOS hostname (letters, digits, '-', '_', '.', at most 35); \
                     it is not written to the switch",
                    wanted
                );
                Some(wanted.to_string())
            }
            (on_device, _) => on_device,
        }
    }

    /// `config system global` / `set hostname` for a name FortiOS accepts
    /// (letters, digits, `-`, `_`, `.`; at most 35 characters); `None` for
    /// anything else, which is never sent.
    fn generate_hostname_commands(name: &str) -> Option<Vec<String>> {
        let valid = !name.is_empty()
            && name.len() <= 35
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        valid.then(|| {
            vec![
                "config system global".to_string(),
                format!("set hostname \"{}\"", name),
                "end".to_string(),
            ]
        })
    }

    /// Management VLAN interfaces keep their management services; every other
    /// VLAN interface is ping-only. Applying a VLAN update must not downgrade
    /// the management interface.
    fn allowaccess_command(is_management: bool) -> String {
        if is_management {
            format!("set allowaccess {}", MANAGEMENT_ALLOWACCESS)
        } else {
            "set allowaccess ping".to_string()
        }
    }

    fn generate_vlan_commands(&self, vlans: &[Vlan]) -> Vec<String> {
        let mut commands = Vec::new();

        // Phase 1: Create VLANs in VLAN database (Layer 2)
        // FortiSwitch does NOT support 'set name' or 'set description' in this context
        // VLANs are created by ID only
        commands.push("config switch vlan".to_string());
        for vlan in vlans {
            commands.push(format!("edit {}", vlan.id));
            // No additional configuration needed - VLAN created by edit alone
            commands.push("next".to_string());
        }
        commands.push("end".to_string());

        // Phase 2: Create VLAN interfaces (SVIs) for Layer 3 functionality if IP config exists
        // This gives VLANs names and allows IP configuration
        for vlan in vlans {
            let needs_svi = !matches!(&vlan.ip_config, crate::models::VlanIpConfig::None);

            if needs_svi {
                commands.push("config system interface".to_string());
                commands.push(format!("edit vlan{}", vlan.id));
                commands.push(format!("set vlanid {}", vlan.id));

                let is_management = self.config.management_vlan == Some(vlan.id);
                if let Some(desc) = &vlan.description {
                    commands.push(format!("set description \"{}\"", desc));
                } else if is_management {
                    commands.push(format!("set description \"{}\"", MANAGEMENT_VLAN_DESCRIPTION));
                }

                commands.push("set type vlan".to_string());
                commands.push("set interface internal".to_string());

                // Configure IP based on ip_config
                match &vlan.ip_config {
                    crate::models::VlanIpConfig::Dhcp => {
                        commands.push("set mode dhcp".to_string());
                        commands.push(Self::allowaccess_command(is_management));
                    }
                    crate::models::VlanIpConfig::Static { address, netmask } => {
                        commands.push(format!("set ip {} {}", address, netmask));
                        commands.push(Self::allowaccess_command(is_management));
                    }
                    crate::models::VlanIpConfig::None => {
                        // No IP configuration
                    }
                }

                commands.push("next".to_string());
                commands.push("end".to_string());
            }
        }

        commands
    }

    fn generate_port_commands(&self, ports: &[Port]) -> Vec<String> {
        let mut commands = Vec::new();

        // Phase 1: VLAN assignments (config switch interface)
        commands.push("config switch interface".to_string());
        for port in ports {
            let interface = self.normalize_port_id(&port.port_id);
            commands.push(format!("edit {}", interface));

            if let Some(desc) = &port.description {
                commands.push(format!("set description \"{}\"", desc));
            }

            match port.inferred_mode() {
                PortMode::Access => {
                    // Access port: native VLAN is untagged, only that VLAN allowed
                    commands.push(format!("set native-vlan {}", port.vlan));
                    commands.push(format!("set allowed-vlans {}", port.vlan));
                    commands.push(format!("set untagged-vlans {}", port.vlan));
                }
                PortMode::Trunk => {
                    // Trunk port: native VLAN + multiple allowed VLANs
                    commands.push(format!("set native-vlan {}", port.vlan));
                    if !port.tagged_vlans.is_empty() {
                        let vlans: Vec<String> =
                            port.tagged_vlans.iter().map(|v| v.to_string()).collect();
                        commands.push(format!("set allowed-vlans {}", vlans.join(" ")));
                    }
                    // Native VLAN is untagged
                    commands.push(format!("set untagged-vlans {}", port.vlan));
                }
            }

            commands.push("next".to_string());
        }
        commands.push("end".to_string());

        // Phase 2: Physical port properties (config switch physical-port)
        commands.push("config switch physical-port".to_string());
        for port in ports {
            let interface = self.normalize_port_id(&port.port_id);
            commands.push(format!("edit {}", interface));

            // Port status (up/down)
            if port.enabled {
                commands.push("set status up".to_string());
            } else {
                commands.push("set status down".to_string());
            }

            // PoE configuration: only ports that have PoE (the 124E has none,
            // the 124F's SFP+ uplinks have none) know the setting; elsewhere
            // FortiOS answers with a parse error.
            if self.config.model().port_supports_poe(&port.port_id) {
                if port.poe_enabled {
                    commands.push("set poe-status enable".to_string());
                } else {
                    commands.push("set poe-status disable".to_string());
                }
            }

            // Speed and duplex
            let speed = self.convert_speed_to_fortiswitch(&port.speed_duplex);
            commands.push(format!("set speed {}", speed));

            commands.push("next".to_string());
        }
        commands.push("end".to_string());

        commands
    }

    fn convert_speed_to_fortiswitch(&self, speed_duplex: &crate::models::SpeedDuplex) -> String {
        use crate::models::SpeedDuplex;
        match speed_duplex {
            SpeedDuplex::Auto => "auto".to_string(),
            SpeedDuplex::TenHalf => "10half".to_string(),
            SpeedDuplex::TenFull => "10full".to_string(),
            SpeedDuplex::HundredHalf => "100half".to_string(),
            SpeedDuplex::HundredFull => "100full".to_string(),
            SpeedDuplex::ThousandFull => "1000full".to_string(),
            SpeedDuplex::TenGFull => "10000full".to_string(),
        }
    }

    /// Parse management VLAN from FortiSwitch running config
    /// Detects VLAN interfaces with IP configuration and allowaccess settings
    /// Returns the VLAN ID if a VLAN interface with IP and management access is found
    fn parse_management_vlan(&self, lines: &[&str]) -> Option<u16> {
        let mut in_system_interface = false;
        let mut in_vlan_interface = false;
        let mut current_vlan_id: Option<u16> = None;
        let mut has_ip = false;
        let mut has_allowaccess = false;
        let mut nesting_depth = 0;  // Track nested config blocks

        for line in lines {
            let trimmed = line.trim();

            // Detect "config system interface"
            if trimmed == "config system interface" {
                in_system_interface = true;
                nesting_depth = 1;  // Start at depth 1
                debug!("  Entering system interface config block (depth=1)");
                continue;
            }

            if in_system_interface {
                // Track nested config blocks (e.g., "config secondaryip")
                if trimmed.starts_with("config ") {
                    nesting_depth += 1;
                    debug!("  Entering nested config block (depth={})", nesting_depth);
                    continue;
                }

                // Detect "end" - exiting a config block
                if trimmed == "end" {
                    nesting_depth -= 1;
                    debug!("  Exiting config block (depth={})", nesting_depth);

                    // Only exit in_system_interface when we exit the top-level block
                    if nesting_depth == 0 {
                        // Check if we found a complete management VLAN before exiting
                        if in_vlan_interface && has_ip && has_allowaccess && current_vlan_id.is_some() {
                            debug!("  Detected management VLAN at end: {:?}", current_vlan_id);
                            return current_vlan_id;
                        }
                        in_system_interface = false;
                        in_vlan_interface = false;
                        current_vlan_id = None;
                        has_ip = false;
                        has_allowaccess = false;
                    }
                    continue;
                }
            }

            if in_system_interface {
                // Detect "edit vlan<id>" or "edit "vlan<id>""
                // Try unquoted format first: edit vlan77
                if let Some(rest) = trimmed.strip_prefix("edit vlan") {
                    if let Some(vlan_str) = rest.split_whitespace().next() {
                        if let Ok(vlan_id) = vlan_str.parse::<u16>() {
                            in_vlan_interface = true;
                            current_vlan_id = Some(vlan_id);
                            has_ip = false;
                            has_allowaccess = false;
                            debug!("  Found VLAN interface: vlan{}", vlan_id);
                        }
                    }
                }
                // Try quoted format: edit "vlan77"
                else if let Some(rest) = trimmed.strip_prefix("edit ") {
                    debug!("    After 'edit ': rest='{}'", rest);
                    // Check if rest starts with quote: "vlan77"
                    if rest.starts_with("\"vlan") {
                        debug!("    Starts with '\"vlan'");
                        // Extract number from "vlan77"
                        if let Some(vlan_start) = rest.strip_prefix("\"vlan") {
                            debug!("    vlan_start='{}'", vlan_start);
                            if let Some(vlan_end) = vlan_start.find('"') {
                                let vlan_str = &vlan_start[..vlan_end];
                                debug!("    vlan_str='{}', trying to parse", vlan_str);
                                if let Ok(vlan_id) = vlan_str.parse::<u16>() {
                                    in_vlan_interface = true;
                                    current_vlan_id = Some(vlan_id);
                                    has_ip = false;
                                    has_allowaccess = false;
                                    debug!("  Found VLAN interface (quoted): vlan{} - will look for IP", vlan_id);
                                } else {
                                    debug!("    Parse failed for '{}'", vlan_str);
                                }
                            }
                        }
                    }
                } else if in_vlan_interface {
                    // DEBUG: Log what we see inside vlan interface
                    if current_vlan_id == Some(77) {
                        debug!("    vlan77 line: {}", trimmed);
                    }

                    // Check for IP configuration
                    // Accept: "set ip ...", "set mode dhcp", or "set mode static"
                    if trimmed.starts_with("set ip ") || trimmed == "set mode dhcp" || trimmed == "set mode static" {
                        has_ip = true;
                        debug!("    Found IP configuration on vlan{:?}", current_vlan_id);
                    }
                    // Check for allowaccess configuration with management access (SSH/HTTPS)
                    else if trimmed.starts_with("set allowaccess ") {
                        // Only consider it management access if it includes SSH or HTTPS
                        if trimmed.contains("ssh") || trimmed.contains("https") {
                            has_allowaccess = true;
                            debug!("    Found management allowaccess on vlan{:?}: {}", current_vlan_id, trimmed);
                        }
                    }
                    // Detect "next" - end of current interface
                    else if trimmed == "next" {
                        // Management VLAN must have both IP and management-level access (SSH/HTTPS)
                        if has_ip && has_allowaccess && current_vlan_id.is_some() {
                            debug!("  Detected management VLAN: {:?}", current_vlan_id);
                            return current_vlan_id;
                        }
                        // Reset for next interface
                        in_vlan_interface = false;
                        current_vlan_id = None;
                        has_ip = false;
                        has_allowaccess = false;
                    }
                }
            }
        }

        // Check if the last interface had IP (in case it's at the end)
        if in_vlan_interface && has_ip && current_vlan_id.is_some() {
            debug!("  Detected management VLAN (at end): {:?}", current_vlan_id);
            return current_vlan_id;
        }

        None
    }

    fn generate_mirror_commands(&self, mirrors: &[PortMirror]) -> Vec<String> {
        let mut commands = vec!["config switch mirror".to_string()];

        for mirror in mirrors {
            commands.push(format!("edit {}", mirror.session_id));

            // Set status
            commands.push("set status active".to_string());

            // Configure destination
            let dest = self.normalize_port_id(&mirror.destination_port);
            commands.push(format!("set dst {}", dest));

            // Configure source ports
            let sources: Vec<String> = mirror
                .source_ports
                .iter()
                .map(|s| self.normalize_port_id(s))
                .collect();

            match mirror.direction {
                MirrorDirection::Rx => {
                    commands.push(format!("set src-ingress {}", sources.join(" ")));
                }
                MirrorDirection::Tx => {
                    commands.push(format!("set src-egress {}", sources.join(" ")));
                }
                MirrorDirection::Both => {
                    commands.push(format!("set src-ingress {}", sources.join(" ")));
                    commands.push(format!("set src-egress {}", sources.join(" ")));
                }
            }

            commands.push("next".to_string());
        }

        commands.push("end".to_string());
        commands
    }

    fn generate_snmp_commands(&self, snmp_config: &crate::models::SnmpConfig) -> Vec<String> {
        let mut commands = Vec::new();

        // Configure SNMP communities with trap receivers
        commands.push("config system snmp community".to_string());

        // If we have trap receivers, configure them within the first community
        if !snmp_config.trap_receivers.is_empty() && !snmp_config.communities.is_empty() {
            // Configure first community with trap receivers
            let community = &snmp_config.communities[0];
            commands.push("edit 1".to_string());
            commands.push(format!("set name \"{}\"", community.name));

            // Enable query and trap statuses
            commands.push("set status enable".to_string());
            commands.push("set query-v1-status enable".to_string());
            commands.push("set query-v2c-status enable".to_string());
            commands.push("set trap-v1-status enable".to_string());
            commands.push("set trap-v2c-status enable".to_string());

            // Configure trap events if specified
            if !snmp_config.enabled_traps.is_empty() {
                let events: Vec<String> = snmp_config
                    .enabled_traps
                    .iter()
                    .map(|t| self.convert_trap_type_to_fortiswitch(t))
                    .collect();
                commands.push(format!("set events {}", events.join(" ")));
            }

            // Configure trap receiver hosts within this community
            commands.push("config hosts".to_string());
            for (idx, receiver) in snmp_config.trap_receivers.iter().enumerate() {
                commands.push(format!("edit {}", idx + 1));
                commands.push(format!("set ip {}", receiver.host));
                commands.push("set interface internal".to_string());
                commands.push("next".to_string());
            }
            commands.push("end".to_string()); // End config hosts

            commands.push("next".to_string());

            // Configure remaining communities (if any) without trap receivers
            for (idx, community) in snmp_config.communities.iter().skip(1).enumerate() {
                commands.push(format!("edit {}", idx + 2));
                commands.push(format!("set name \"{}\"", community.name));
                commands.push("set status enable".to_string());
                commands.push("set query-v1-status enable".to_string());
                commands.push("set query-v2c-status enable".to_string());
                commands.extend(Self::snmp_allowed_hosts_commands(community));
                commands.push("next".to_string());
            }
        } else {
            // No trap receivers - just configure communities
            for (idx, community) in snmp_config.communities.iter().enumerate() {
                commands.push(format!("edit {}", idx + 1));
                commands.push(format!("set name \"{}\"", community.name));
                commands.push("set status enable".to_string());
                commands.push("set query-v1-status enable".to_string());
                commands.push("set query-v2c-status enable".to_string());
                commands.extend(Self::snmp_allowed_hosts_commands(community));
                commands.push("next".to_string());
            }
        }

        commands.push("end".to_string());

        commands
    }

    fn convert_trap_type_to_fortiswitch(&self, trap: &crate::models::TrapType) -> String {
        use crate::models::TrapType;
        match trap {
            TrapType::MacNotify => "mac-notify".to_string(),
            TrapType::LinkChange => "link-up-down".to_string(),
            TrapType::All => "all".to_string(),
        }
    }

    fn normalize_port_id(&self, port_id: &str) -> String {
        // FortiSwitch uses formats like "port1", "port2", etc.
        if port_id.starts_with("port") {
            return port_id.to_string();
        }

        // Convert simple format "1" or "1/0/1" to FortiSwitch format
        if let Some(last) = port_id.split('/').next_back() {
            return format!("port{}", last);
        }

        format!("port{}", port_id)
    }

    /// Commands to disable PoE on a single port (for the operational PoE-reset
    /// action), mirroring the per-port syntax used by `generate_port_commands`.
    pub fn poe_disable_commands(&self, port_id: &str) -> Vec<String> {
        let interface = self.normalize_port_id(port_id);
        vec![
            "config switch physical-port".to_string(),
            format!("edit {}", interface),
            "set poe-status disable".to_string(),
            "next".to_string(),
            "end".to_string(),
        ]
    }

    /// Commands to re-enable PoE on a single port (for the operational
    /// PoE-reset action), mirroring the per-port syntax used by
    /// `generate_port_commands`.
    pub fn poe_enable_commands(&self, port_id: &str) -> Vec<String> {
        let interface = self.normalize_port_id(port_id);
        vec![
            "config switch physical-port".to_string(),
            format!("edit {}", interface),
            "set poe-status enable".to_string(),
            "next".to_string(),
            "end".to_string(),
        ]
    }

    /// Query the switch's learned MAC-address table (FDB), connecting for
    /// the duration of this one command only (same connect/execute/disconnect
    /// lifecycle as `parse_current_state`'s block reads) so this can't
    /// collide with a concurrent watch-loop reconcile any worse than any
    /// other on-demand operation already does.
    ///
    /// Returns both the parsed entries (best-effort) and the raw command
    /// output, so a parser gap doesn't hide the answer entirely.
    ///
    /// `get switch mac-address list` (the first guess at this command) was
    /// rejected outright by real S124FF firmware ("command parse error
    /// before 'mac-address'", found live against IT-02876-sw1 via
    /// provision@'s integration testing). `diagnose switch mac-address
    /// list` is the standalone-mode equivalent of FortiGate-managed mode's
    /// documented `diagnose switch-controller switch-info mac-table
    /// <serial>` — still unconfirmed against this exact firmware's output
    /// shape, hence `parse_mac_table` handling two candidate formats.
    pub async fn get_mac_table(&mut self) -> Result<(Vec<MacTableEntry>, String), VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let raw = client
            .execute_command("diagnose switch mac-address list")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // FortiOS returns command failures as plain CLI text on an
        // otherwise-successful transport read, not a transport-level error
        // -- found live (0.12.0's wrong command name returned HTTP 200 with
        // an empty parsed table instead of a real error, masking the
        // failure as "genuinely nothing connected").
        if is_command_rejected(&raw) {
            return Err(VendorError::CommandError(format!(
                "Switch rejected 'diagnose switch mac-address list': {}",
                raw.trim()
            )));
        }

        Ok((parse_mac_table(&raw), raw))
    }

    /// Query live per-port operational status (link/speed/duplex),
    /// connecting for the duration of this one command only. Distinct from
    /// `parse_current_state`'s `show switch physical-port` block (which
    /// reads back *configured* state — admin enabled/PoE-enabled/speed
    /// setting); `get switch physical-port` (no "show") is FortiOS's
    /// operational/live-status equivalent and includes real link-status.
    ///
    /// UNVERIFIED against real hardware — built from a documented example
    /// (`config switch physical-port` / `edit portN` / `get` showing
    /// `name :` / `link-status :` / `speed :` / `duplex :` key-value
    /// blocks); the exact top-level (non-edit-context) output shape hasn't
    /// been confirmed on this firmware. Raw output is always included so a
    /// parsing gap doesn't hide the answer.
    pub async fn get_port_status(&mut self) -> Result<(Vec<PortStatusEntry>, String), VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let raw = client
            .execute_command("get switch physical-port")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        if is_command_rejected(&raw) {
            return Err(VendorError::CommandError(format!(
                "Switch rejected 'get switch physical-port': {}",
                raw.trim()
            )));
        }

        Ok((parse_port_status(&raw), raw))
    }

    fn generate_remove_vlan_commands(&self, vlan_ids: &[u16]) -> Vec<String> {
        let mut commands = vec!["config switch vlan".to_string()];

        for vlan_id in vlan_ids {
            commands.push(format!("delete {}", vlan_id));
        }

        commands.push("end".to_string());
        commands
    }

    fn generate_remove_mirror_commands(&self, session_ids: &[String]) -> Vec<String> {
        let mut commands = vec!["config switch mirror".to_string()];

        for session_id in session_ids {
            commands.push(format!("delete {}", session_id));
        }

        commands.push("end".to_string());
        commands
    }

    async fn remove_vlans(&mut self, vlan_ids: &[u16]) -> Result<ConfigResult, VendorError> {
        let commands = self.generate_remove_vlan_commands(vlan_ids);
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Removed {} VLANs", vlan_ids.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    async fn remove_mirrors(&mut self, session_ids: &[String]) -> Result<ConfigResult, VendorError> {
        let commands = self.generate_remove_mirror_commands(session_ids);
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Removed {} port mirrors", session_ids.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    async fn configure_snmp(
        &mut self,
        snmp_config: &crate::models::SnmpConfig,
    ) -> Result<ConfigResult, VendorError> {
        Self::check_snmp_limits(snmp_config)?;
        let mut commands = Vec::new();
        if !snmp_config.communities.is_empty() {
            self.warn_if_mgmt_access_unknown();
            commands.extend(Self::snmp_prerequisite_commands(self.snmp_sysinfo_enabled, &self.mgmt_access));
        }
        commands.extend(self.generate_snmp_commands(snmp_config));
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: "Configured SNMP settings".to_string(),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    /// Apply granular SNMP diff - only changes what's necessary
    /// FortiSwitch SNMP uses a more complex nested structure than Aruba/Cisco,
    /// so we need to handle communities and hosts differently
    async fn apply_snmp_diff(
        &mut self,
        snmp_diff: &crate::models::SnmpStateDiff,
    ) -> Result<ConfigResult, VendorError> {
        let mut commands = Vec::new();
        let mut actions = Vec::new();

        // Only proceed if we have changes
        let has_community_changes = !snmp_diff.communities_to_add.is_empty()
            || !snmp_diff.communities_to_remove.is_empty()
            || !snmp_diff.communities_to_update.is_empty();
        let has_receiver_changes = !snmp_diff.trap_receivers_to_add.is_empty()
            || !snmp_diff.trap_receivers_to_remove.is_empty();
        let has_trap_changes = !snmp_diff.traps_to_enable.is_empty()
            || !snmp_diff.traps_to_disable.is_empty();

        if !has_community_changes && !has_receiver_changes && !has_trap_changes {
            info!("No SNMP changes needed - config is already in desired state");
            return Ok(ConfigResult {
                switch: self.config.hostname().to_string(),
                success: true,
                message: "SNMP configuration already in desired state".to_string(),
                commands_executed: vec![],
                timestamp: chrono::Utc::now(),
            });
        }

        if let Some(desired) = crate::snmp_reads::effective_snmp(&self.config) {
            Self::check_snmp_limits(&desired)?;
        }

        // Reachability first: SNMP only answers once sysinfo is enabled and
        // `snmp` is allowed on the management address. Only when communities
        // are being added or rewritten; removing them must not touch it.
        if !snmp_diff.communities_to_add.is_empty() || !snmp_diff.communities_to_update.is_empty() {
            self.warn_if_mgmt_access_unknown();
            commands.extend(Self::snmp_prerequisite_commands(self.snmp_sysinfo_enabled, &self.mgmt_access));
        }

        // FortiSwitch SNMP uses "config system snmp community" -> "edit X" structure
        commands.push("config system snmp community".to_string());

        // Indices that stay occupied: everything on the switch except what
        // is being removed or rewritten (those are deleted first, so their
        // slot can be reused by the rewrite itself).
        let mut occupied: std::collections::HashSet<u32> =
            self.snmp_community_indices.values().map(|&i| u32::from(i)).collect();

        // Remove communities. FortiSwitch's "config system snmp community"
        // is index-based — `delete <name>` is silently a no-op (confirmed
        // on real hardware: the community was still present on the next
        // read). Delete by the numeric index recorded from the most recent
        // parse_current_state; fall back to the name if we never saw this
        // community there (shouldn't happen for something we're trying to
        // remove, but better than sending nothing).
        for community_name in &snmp_diff.communities_to_remove {
            info!("Removing SNMP community: {}", crate::redact::MASK);
            let target = match self.snmp_community_indices.get(community_name) {
                Some(idx) => {
                    occupied.remove(&u32::from(*idx));
                    idx.to_string()
                }
                None => community_name.clone(),
            };
            commands.push(format!("delete {}", target));
            actions.push(format!("removed community '{}'", crate::redact::MASK));
        }

        // Update existing communities: FortiOS has no per-field "change the
        // hosts" for a community we only know by name, so rewrite the entry
        // at its own index (delete, then add it back with the new settings).
        // Access levels don't exist on FortiSwitch (SNMP is read-only), so
        // the allowed-managers list is what an update is about.
        for community in &snmp_diff.communities_to_update {
            info!("Updating SNMP community: {}", crate::redact::MASK);
            let index = match self.snmp_community_indices.get(&community.name) {
                Some(idx) => {
                    commands.push(format!("delete {}", idx));
                    u32::from(*idx)
                }
                None => {
                    // Not on the switch under that name: treat as an add.
                    let free = Self::free_snmp_index(&occupied);
                    occupied.insert(free);
                    free
                }
            };
            commands.extend(Self::snmp_community_block(index, community)?);
            actions.push(format!("updated community '{}'", crate::redact::MASK));
        }

        // Add new communities, each at a free index (never one that stays).
        for community in &snmp_diff.communities_to_add {
            info!("Adding SNMP community: {}", crate::redact::MASK);
            let index = Self::free_snmp_index(&occupied);
            occupied.insert(index);
            commands.extend(Self::snmp_community_block(index, community)?);
            actions.push(format!("added community '{}'", crate::redact::MASK));
        }

        commands.push("end".to_string());

        // Handle trap receivers - these are nested under communities in FortiSwitch
        // For simplicity, we'll add new receivers to community 1
        if !snmp_diff.trap_receivers_to_add.is_empty() {
            commands.push("config system snmp community".to_string());
            commands.push("edit 1".to_string());
            commands.push("config hosts".to_string());

            for (idx, receiver) in snmp_diff.trap_receivers_to_add.iter().enumerate() {
                info!("Adding SNMP trap receiver: {}", receiver.host);
                let host_idx = 100 + idx; // Use high index to avoid conflicts
                commands.push(format!("edit {}", host_idx));
                commands.push(format!("set ip {}", receiver.host));
                commands.push("set interface internal".to_string());
                commands.push("next".to_string());
                actions.push(format!("added trap receiver '{}'", receiver.host));
            }

            commands.push("end".to_string()); // End config hosts
            commands.push("next".to_string());
            commands.push("end".to_string()); // End config snmp community
        }

        // Handle trap receiver removals
        for host in &snmp_diff.trap_receivers_to_remove {
            info!("Removing SNMP trap receiver: {}", host);
            // FortiSwitch requires finding the host index - simplified approach
            commands.push("config system snmp community".to_string());
            commands.push("edit 1".to_string());
            commands.push("config hosts".to_string());
            // Note: Would need to find the index by IP in real implementation
            commands.push(format!("delete {}", host)); // May not work directly
            commands.push("end".to_string());
            commands.push("next".to_string());
            commands.push("end".to_string());
            actions.push(format!("removed trap receiver '{}'", host));
        }

        // Execute the commands
        info!("Applying {} SNMP changes: {:?}", actions.len(), actions);
        debug!("SNMP diff commands: {:?}", crate::redact::redact_commands(&commands));

        let client = self.client.as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        client.execute_commands(&commands).await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Applied {} SNMP changes", actions.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }
}

#[async_trait]
impl SwitchVendor for FortiswitchSwitch {
    async fn connect(&mut self) -> Result<(), VendorError> {
        // Get retry settings
        let max_retries = self.config.settings.max_retries;
        let retry_delay_secs = 5; // 5 seconds between retries

        let client = match self.config.credentials().connection_type {
            ConnectionType::Ssh => {
                let mut ssh_client = SshClient::new(
                    self.config.management_ip().to_string(),
                    self.config.credentials().port,
                )
                .with_debug_mode(self.runtime_config.debug)
                .with_dry_run(self.runtime_config.dry_run)
                .with_connect_timeout(std::time::Duration::from_secs(self.config.settings.ssh_timeout_secs));

                // Use connect_with_retry for retry logic
                ssh_client
                    .connect_with_retry(self.config.credentials(), max_retries, retry_delay_secs)
                    .await
                    .map_err(|e| VendorError::SshError(e.to_string()))?;

                // Exit any existing config context first (FortiSwitch may be in config mode from previous session)
                let _ = ssh_client.execute_command("end").await;
                let _ = ssh_client.execute_command("end").await; // Second end in case nested

                // FortiSwitch pagination control: a long `show` response (e.g.
                // `show switch interface` on a switch with many ports) triggers
                // a "--More--" pager prompt that the client never advances past,
                // hanging until the read times out. Confirmed on real hardware
                // (FortiSwitch 124F-FPOE) once `parse_current_state` started
                // issuing multi-block `show` commands. Best-effort: some models
                // may not support this exact command, so failures are ignored,
                // same as the "end" calls above.
                let _ = ssh_client.execute_command("config system console").await;
                let _ = ssh_client.execute_command("set output standard").await;
                let _ = ssh_client.execute_command("end").await;

                ConnectionClient::Ssh(ssh_client)
            }
            ConnectionType::Serial => {
                let serial_device = self
                    .config
                    .credentials()
                    .serial_device
                    .as_ref()
                    .ok_or_else(|| {
                        VendorError::ValidationError("No serial device specified".to_string())
                    })?;

                let mut serial_client = SerialClient::new(
                    serial_device.clone(),
                    self.config.credentials().baud_rate,
                )
                .with_debug_mode(self.runtime_config.debug)
                .with_dry_run(self.runtime_config.dry_run);

                // Use connect_with_retry for retry logic
                serial_client
                    .connect_with_retry(max_retries, retry_delay_secs)
                    .await
                    .map_err(|e| VendorError::SshError(e.to_string()))?;

                // Login via serial. Uses the factory-default fallback: if the
                // configured password is rejected, FortiOS's admin account
                // may still be at its blank factory default (never
                // bootstrapped), so a single retry with a blank password is
                // attempted — completing the forced password-change prompt
                // with the configured password if the switch presents it.
                if let Some(password) = &self.config.credentials().password {
                    serial_client
                        .login_with_factory_default_fallback(
                            &self.config.credentials().username,
                            password,
                        )
                        .await
                        .map_err(|e| VendorError::SshError(e.to_string()))?;
                } else {
                    return Err(VendorError::ValidationError(
                        "No password provided for serial connection".to_string(),
                    ));
                }

                // Exit any existing config context first (FortiSwitch may be in config mode from previous session)
                // This ensures we're at the root prompt before attempting configuration
                let _ = serial_client.execute_command("end").await;
                let _ = serial_client.execute_command("end").await; // Second end in case nested

                // FortiSwitch pagination control: a long `show` response (e.g.
                // `show switch interface` on a switch with many ports) triggers
                // a "--More--" pager prompt that the client never advances past,
                // hanging until the read times out. Confirmed on real hardware
                // (FortiSwitch 124F-FPOE) once `parse_current_state` started
                // issuing multi-block `show` commands. Best-effort: some models
                // may not support this exact command, so failures are ignored,
                // same as the "end" calls above.
                let _ = serial_client.execute_command("config system console").await;
                let _ = serial_client.execute_command("set output standard").await;
                let _ = serial_client.execute_command("end").await;

                ConnectionClient::Serial(serial_client)
            }
        };

        self.client = Some(client);
        info!("Connected to FortiSwitch: {}", self.config.hostname());
        Ok(())
    }

    fn supports_session_reuse(&self) -> bool {
        !self.client.as_ref().is_some_and(ConnectionClient::timed_out)
    }

    async fn resume_session(&mut self) -> Result<(), VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("no open session to resume".to_string()))?;
        if client.timed_out() {
            return Err(VendorError::SshError("the open session timed out earlier".to_string()));
        }
        client.probe().await.map_err(|e| VendorError::SshError(e.to_string()))?;
        // The last operation may have left the CLI inside a `config` block.
        client
            .execute_command("end")
            .await
            .map_err(|e| VendorError::SshError(e.to_string()))?;
        Ok(())
    }

    async fn get_mac_table(&mut self) -> Result<(Vec<MacTableEntry>, String), VendorError> {
        FortiswitchSwitch::get_mac_table(self).await
    }

    async fn get_port_status(&mut self) -> Result<(Vec<PortStatusEntry>, String), VendorError> {
        FortiswitchSwitch::get_port_status(self).await
    }

    async fn disconnect(&mut self) -> Result<(), VendorError> {
        if let Some(mut client) = self.client.take() {
            client
                .disconnect()
                .await
                .map_err(|e| VendorError::SshError(e.to_string()))?;
        }
        Ok(())
    }

    async fn parse_current_state(&mut self) -> Result<SwitchState, VendorError> {
        let raw = self.get_running_config_blocks().await?;

        // Serial connections commonly carry ANSI escape sequences; strip them
        // before parsing, same as the Aruba parser does.
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap();
        let clean = |s: &str| ansi_regex.replace_all(s, "").to_string();
        let system_interface = clean(&raw.system_interface);
        let switch_vlan = clean(&raw.switch_vlan);
        let switch_interface = clean(&raw.switch_interface);
        let physical_port = clean(&raw.physical_port);
        let switch_mirror = clean(&raw.switch_mirror);
        let snmp_community = clean(&raw.snmp_community);

        // TEMP DIAGNOSTIC: full raw block content, to debug real-hardware
        // parsing discrepancies. Trace level only (not printed by default).
        trace!("RAW show system interface:\n{}", system_interface);
        trace!("RAW show switch vlan:\n{}", switch_vlan);
        trace!("RAW show switch interface:\n{}", switch_interface);
        trace!("RAW show switch physical-port:\n{}", physical_port);
        trace!("RAW show switch mirror:\n{}", switch_mirror);
        trace!("RAW show system snmp community:\n{}", crate::redact::redact_config_text(&snmp_community));

        let system_interface_lines: Vec<&str> = system_interface.lines().collect();

        // Parse management VLAN (detect VLAN interfaces with IP and allowaccess)
        let management_vlan = self.parse_management_vlan(&system_interface_lines);

        // Every other VLAN detail (ip_config, description) the device can
        // actually tell us also comes from this same block.
        let svi_details = self.parse_svi_details(&system_interface_lines);

        // The VLAN database (`config switch vlan`) is the only place a VLAN
        // with no Layer-3 interface still shows up — and the only reliable
        // source of "does this id exist on the device at all".
        let vlan_ids = self.parse_switch_vlan_ids(&switch_vlan.lines().collect::<Vec<&str>>());

        // FortiSwitch never persists a VLAN's *name* to the device (see
        // `generate_vlan_commands`) — only its numeric id, and optionally a
        // Layer-3 interface description. So a VLAN's name always comes from
        // the desired config when we know it; the id itself is the one
        // thing genuinely read back from hardware.
        let mut vlans = Vec::new();
        for id in vlan_ids {
            let svi = svi_details.get(&id);
            let desired = self.config.vlans.iter().find(|v| v.id == id);

            let name = desired
                .map(|v| v.name.clone())
                .or_else(|| svi.and_then(|s| s.description.clone()))
                .unwrap_or_else(|| format!("vlan{}", id));
            let description = vlan_description_from_device(
                svi.and_then(|s| s.description.as_deref()),
                desired.and_then(|v| v.description.as_deref()),
            );
            let ip_config = svi
                .map(|s| s.ip_config.clone())
                .unwrap_or(VlanIpConfig::None);

            vlans.push(Vlan { id, name, description, ip_config });
        }

        let interfaces = self.parse_switch_interface_ports(&switch_interface.lines().collect::<Vec<&str>>());
        let physical = self.parse_physical_ports(&physical_port.lines().collect::<Vec<&str>>());
        let ports = self.build_ports(interfaces, physical);

        let port_mirrors = self.parse_switch_mirrors(&switch_mirror.lines().collect::<Vec<&str>>());
        let snmp_community_lines: Vec<&str> = snmp_community.lines().collect();
        let mut snmp = self.parse_snmp_community(&snmp_community_lines);
        self.snmp_community_indices = Self::parse_snmp_community_indices(&snmp_community_lines);
        // Read-only SNMP can't report an access level: adopt the desired one so
        // it never shows up as a difference (see `adopt_desired_access`).
        if let (Some(parsed), Some(desired)) = (snmp.as_mut(), crate::snmp_reads::effective_snmp(&self.config)) {
            Self::adopt_desired_access(parsed, &desired);
        }
        // What SNMP needs besides a community: the agent switched on, and `snmp`
        // allowed on the address queries are sent to.
        let snmp_sysinfo = clean(&raw.snmp_sysinfo);
        self.snmp_sysinfo_enabled =
            Some(Self::parse_snmp_sysinfo_enabled(&snmp_sysinfo.lines().collect::<Vec<&str>>()));
        let leases = Self::parse_interface_addresses(&clean(&raw.interface_addresses).lines().collect::<Vec<&str>>());
        self.mgmt_access = Self::resolve_mgmt_access(&system_interface_lines, &leases, self.config.management_ip());

        // Verify hardware model by running "get system status"
        // This returns lines like "Version: FortiSwitch-108F-POE v7.2.8,build0660,..."
        let warnings = self.detect_hardware_model().await;

        debug!(
            "Parsed FortiSwitch state for {}: {} VLANs, {} ports, {} mirrors, SNMP: {}, Management VLAN: {:?}",
            self.config.hostname(),
            vlans.len(),
            ports.len(),
            port_mirrors.len(),
            if snmp.is_some() { "configured" } else { "not configured" },
            management_vlan
        );

        // A configured hostname FortiOS would refuse is reported as already in
        // place: otherwise every apply would see a difference it can never fix.
        let hostname = Self::state_hostname(self.device_hostname.clone(), self.config.hostname.as_deref());

        Ok(SwitchState {
            vlans,
            ports,
            port_mirrors,
            snmp,
            management_vlan,
            hostname,
            warnings,
        })
    }

    async fn apply_diff(&mut self, diff: &StateDiff) -> Result<Vec<ConfigResult>, VendorError> {
        let mut results = Vec::new();

        // Remove old VLANs
        if !diff.vlans_to_remove.is_empty() {
            debug!("Removing {} VLANs", diff.vlans_to_remove.len());
            results.push(self.remove_vlans(&diff.vlans_to_remove).await?);
        }

        // Add new VLANs
        if !diff.vlans_to_add.is_empty() {
            debug!("Adding {} VLANs", diff.vlans_to_add.len());
            results.push(self.configure_vlans(&diff.vlans_to_add).await?);
        }

        // Update changed VLANs
        if !diff.vlans_to_update.is_empty() {
            debug!("Updating {} VLANs", diff.vlans_to_update.len());
            results.push(self.configure_vlans(&diff.vlans_to_update).await?);
        }

        // Configure changed ports
        if !diff.ports_to_configure.is_empty() {
            debug!("Configuring {} ports", diff.ports_to_configure.len());
            results.push(self.configure_ports(&diff.ports_to_configure).await?);
        }

        // Reset unconfigured ports to default state
        if !diff.ports_to_reset.is_empty() {
            debug!("Resetting {} unconfigured ports to default state", diff.ports_to_reset.len());
            results.push(self.reset_ports(&diff.ports_to_reset).await?);
        }

        // Configure mirror destination ports with baseline settings before mirror setup
        if !diff.mirror_dest_ports_to_configure.is_empty() {
            debug!("Configuring {} mirror destination ports", diff.mirror_dest_ports_to_configure.len());
            results.push(self.configure_mirror_dest_ports(&diff.mirror_dest_ports_to_configure).await?);
        }

        // Remove old mirrors
        if !diff.mirrors_to_remove.is_empty() {
            debug!("Removing {} port mirrors", diff.mirrors_to_remove.len());
            results.push(self.remove_mirrors(&diff.mirrors_to_remove).await?);
        }

        // Add new mirrors
        if !diff.mirrors_to_add.is_empty() {
            debug!("Adding {} port mirrors", diff.mirrors_to_add.len());
            results.push(self.configure_port_mirrors(&diff.mirrors_to_add).await?);
        }

        // Update changed mirrors
        if !diff.mirrors_to_update.is_empty() {
            debug!("Updating {} port mirrors", diff.mirrors_to_update.len());
            results.push(self.configure_port_mirrors(&diff.mirrors_to_update).await?);
        }

        // Configure SNMP if changed - use granular diff when available
        if let Some(snmp_diff) = &diff.snmp_diff {
            if snmp_diff.has_changes() {
                debug!("Applying granular SNMP diff");
                results.push(self.apply_snmp_diff(snmp_diff).await?);
            }
        } else if diff.snmp_config_changed {
            // Fallback to legacy full replacement (should rarely happen)
            if let Some(snmp_config) = &diff.snmp_config {
                debug!("Configuring SNMP (legacy full replacement)");
                results.push(self.configure_snmp(snmp_config).await?);
            } else {
                debug!("Removing SNMP configuration");
                // TODO: Add SNMP removal commands if needed
            }
        }

        // Configure management VLAN if changed
        if diff.management_vlan_changed {
            if let Some(vlan_id) = diff.management_vlan {
                info!("Configuring management VLAN: {}", vlan_id);
                results.push(self.configure_management_vlan(vlan_id).await?);
            } else {
                info!("Removing management VLAN configuration");
                results.push(self.remove_management_vlan().await?);
            }
        }

        // The console prompt carries the hostname, so write it last.
        if let Some(name) = &diff.hostname {
            results.push(self.configure_hostname(name).await?);
        }

        Ok(results)
    }

    async fn configure_vlans(&mut self, vlans: &[Vlan]) -> Result<ConfigResult, VendorError> {
        let commands = self.generate_vlan_commands(vlans);
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Configured {} VLANs", vlans.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    async fn configure_ports(&mut self, ports: &[Port]) -> Result<ConfigResult, VendorError> {
        let commands = self.generate_port_commands(ports);
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Configured {} ports", ports.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    async fn configure_port_mirrors(
        &mut self,
        mirrors: &[PortMirror],
    ) -> Result<ConfigResult, VendorError> {
        let commands = self.generate_mirror_commands(mirrors);
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Configured {} port mirrors", mirrors.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    fn generate_commands_for_diff(&self, diff: &StateDiff) -> crate::models::CommandPreview {
        let mut preview = crate::models::CommandPreview::default();

        if !diff.vlans_to_remove.is_empty() {
            preview.vlan_commands.extend(self.generate_remove_vlan_commands(&diff.vlans_to_remove));
        }
        if !diff.vlans_to_add.is_empty() {
            preview.vlan_commands.extend(self.generate_vlan_commands(&diff.vlans_to_add));
        }
        if !diff.vlans_to_update.is_empty() {
            preview.vlan_commands.extend(self.generate_vlan_commands(&diff.vlans_to_update));
        }
        if !diff.ports_to_configure.is_empty() {
            preview.port_commands.extend(self.generate_port_commands(&diff.ports_to_configure));
        }
        if !diff.mirrors_to_remove.is_empty() {
            preview.mirror_commands.extend(self.generate_remove_mirror_commands(&diff.mirrors_to_remove));
        }
        if !diff.mirrors_to_add.is_empty() {
            preview.mirror_commands.extend(self.generate_mirror_commands(&diff.mirrors_to_add));
        }
        if !diff.mirrors_to_update.is_empty() {
            preview.mirror_commands.extend(self.generate_mirror_commands(&diff.mirrors_to_update));
        }
        if let Some(snmp_config) = &diff.snmp_config {
            if diff.snmp_config_changed {
                preview.snmp_commands.extend(self.generate_snmp_commands(snmp_config));
            }
        }
        if let Some(commands) = diff.hostname.as_deref().and_then(Self::generate_hostname_commands) {
            preview.other_commands.extend(commands);
        }

        preview
    }

    async fn execute_raw_commands(&mut self, commands: &[String]) -> Result<Vec<String>, VendorError> {
        let client = self.client.as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;
        let outputs = client.execute_commands(commands).await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;
        super::traits::check_refusals(commands, &outputs, &["command parse error", "Command fail"])?;
        Ok(outputs)
    }

    fn get_warnings(&self) -> Vec<String> {
        self.current_state
            .as_ref()
            .map(|s| s.warnings.clone())
            .unwrap_or_default()
    }

    async fn apply_configuration(&mut self) -> Result<Vec<ConfigResult>, VendorError> {
        // Parse current state
        debug!("Parsing current state from {}", self.config.hostname());
        let current = self.parse_current_state().await?;

        super::traits::check_empty_state_safety(
            &current,
            self.config.vlans.len(),
            self.config.ports.len(),
            self.config.hostname(),
        )?;

        // Store current state for warnings retrieval
        self.current_state = Some(current.clone());

        // Compute diff
        debug!("Computing configuration differences");
        let diff = crate::diff::compute_diff(&current, &self.config, self.enforce_port_config);

        // Early return if no changes
        if !diff.has_changes() {
            info!("No configuration changes needed for {}", self.config.hostname());
            return Ok(vec![]);
        }

        // Apply diff
        info!("Applying configuration changes to {}", self.config.hostname());
        let results = self.apply_diff(&diff).await?;

        // Post-apply convergence check: re-parse state and verify changes took effect
        debug!("Verifying configuration convergence for {}", self.config.hostname());
        match self.parse_current_state().await {
            Ok(mut post_apply_state) => {
                let remaining = crate::diff::compute_diff(&post_apply_state, &self.config, self.enforce_port_config);
                if remaining.has_changes() {
                    let summary = remaining.remaining_changes_summary();
                    warn!(
                        "Configuration did not fully converge for {}: still pending: {}",
                        self.config.hostname(), summary
                    );
                    post_apply_state.warnings.push(format!(
                        "Configuration did not converge: {}", summary
                    ));
                } else {
                    debug!("Configuration fully converged for {}", self.config.hostname());
                }
                self.current_state = Some(post_apply_state);
            }
            Err(e) => {
                warn!("Could not verify convergence for {}: {}", self.config.hostname(), e);
            }
        }

        Ok(results)
    }

    async fn save_configuration(&mut self) -> Result<(), VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        client
            .execute_command("execute backup config flash default-config")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        info!("Configuration saved on {}", self.config.hostname());
        Ok(())
    }

    async fn get_running_config(&mut self) -> Result<String, VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        // Use "show system interface" which includes VLAN interfaces
        // (show full-configuration doesn't include dynamically created VLAN interfaces)
        let config = client
            .execute_command("show system interface")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(config)
    }

    fn validate_configuration(&self) -> Result<(), VendorError> {
        // Validate VLAN IDs
        for vlan in &self.config.vlans {
            if vlan.id < 1 || vlan.id > 4094 {
                return Err(VendorError::ValidationError(format!(
                    "Invalid VLAN ID: {}",
                    vlan.id
                )));
            }
        }

        // Validate port configurations
        for port in &self.config.ports {
            if port.vlan < 1 || port.vlan > 4094 {
                return Err(VendorError::ValidationError(format!(
                    "Invalid VLAN ID on port {}: {}",
                    port.port_id, port.vlan
                )));
            }
        }

        // SNMP: community count and manager lists must fit a FortiSwitch.
        if let Some(snmp) = crate::snmp_reads::effective_snmp(&self.config) {
            Self::check_snmp_limits(&snmp)?;
        }

        Ok(())
    }

    async fn run_validation_tests(
        &mut self,
        validation_config: &crate::validation::ValidationConfig,
    ) -> Result<crate::validation::ValidationResult, VendorError> {
        use crate::validation::ValidationResult;
        use std::time::Instant;

        info!("Running validation tests for {}", self.config.hostname());

        let start = Instant::now();
        let mut result = ValidationResult::new();

        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        // Run each test
        for test in &validation_config.tests {
            let test_result = crate::validation::tests::execute_test(
                test,
                client,
                self.config.management_ip(),
            ).await;

            match test_result {
                Ok(()) => {
                    result.record_success();
                }
                Err(failure) => {
                    result.record_failure(failure);
                }
            }

            // Stop if a required test failed and we're over the time budget
            if !result.passed && start.elapsed() > validation_config.timeout {
                warn!("Validation timeout reached after {:?}", start.elapsed());
                break;
            }
        }

        result.finalize(start.elapsed());

        info!(
            "Validation completed: {}/{} tests passed in {:?}",
            result.tests_passed,
            result.tests_run,
            result.duration
        );

        Ok(result)
    }

    async fn rollback_configuration(
        &mut self,
        method: crate::validation::RollbackMethod,
    ) -> Result<(), VendorError> {
        use crate::validation::RollbackMethod;

        info!("Rolling back configuration on {} using method: {:?}", self.config.hostname(), method);

        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        match method {
            RollbackMethod::Reload => {
                warn!("Reloading switch {} - this will cause downtime", self.config.hostname());

                // For FortiSwitch, use 'execute reboot'
                client
                    .execute_command("execute reboot")
                    .await
                    .map_err(|e| VendorError::CommandError(format!("Reboot failed: {}", e)))?;

                info!("Reboot initiated on {}", self.config.hostname());
            }
            RollbackMethod::RestoreBackup => {
                info!("Restoring configuration from saved config");

                // For FortiSwitch, restore from last saved config
                client
                    .execute_command("execute restore config")
                    .await
                    .map_err(|e| VendorError::CommandError(format!("Restore failed: {}", e)))?;

                info!("Configuration restored on {}", self.config.hostname());
            }
            RollbackMethod::RevertCommands => {
                warn!("Revert commands method not fully implemented for FortiSwitch, using restore backup instead");

                // Fallback to restore backup
                client
                    .execute_command("execute restore config")
                    .await
                    .map_err(|e| VendorError::CommandError(format!("Revert failed: {}", e)))?;

                info!("Configuration reverted on {}", self.config.hostname());
            }
        }

        Ok(())
    }
}

// Additional helper methods for FortiswitchSwitch
impl FortiswitchSwitch {
    /// Every FortiOS CLI block `parse_current_state` needs, fetched with one
    /// `show` command per block. FortiOS's `show` output for a config path
    /// mirrors the `config ... edit ... set ... next ... end` syntax used to
    /// write it (already relied on by `parse_management_vlan` for `show
    /// system interface`), so each block below is parsed with the same
    /// nested-`config`/`end` walk.
    ///
    /// Distinct from the `get_running_config` trait method (a single-string
    /// "show me the raw config" used elsewhere, e.g. the dashboard's raw
    /// config view) — that one keeps its original single-command behavior
    /// unchanged; this is only for `parse_current_state`'s own use.
    async fn get_running_config_blocks(&mut self) -> Result<FortiSwitchConfigBlocks, VendorError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        // "show system interface" includes VLAN Layer-3 interfaces
        // (show full-configuration doesn't include dynamically created VLAN interfaces).
        let system_interface = client
            .execute_command("show system interface")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // The VLAN database — the only place a VLAN with no Layer-3
        // interface still shows up.
        let switch_vlan = client
            .execute_command("show switch vlan")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // Per-port VLAN membership (native/allowed VLANs, description).
        let switch_interface = client
            .execute_command("show switch interface")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // Per-port physical properties (status, PoE, speed).
        let physical_port = client
            .execute_command("show switch physical-port")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // Port mirror (SPAN) sessions.
        let switch_mirror = client
            .execute_command("show switch mirror")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // SNMP communities, trap receivers, and enabled trap events.
        let snmp_community = client
            .execute_command("show system snmp community")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // Whether the SNMP agent is switched on at all (`sysinfo`).
        let snmp_sysinfo = client
            .execute_command("show system snmp sysinfo")
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        // Current interface addresses, DHCP leases included (`show` omits them).
        // Only used to find which interface owns the management IP, so a
        // failure is logged, not fatal: SNMP setup then warns it can't tell.
        let interface_addresses = match client.execute_command("get system interface").await {
            Ok(output) => output,
            Err(e) => {
                warn!("Could not read interface addresses (get system interface): {}", e);
                String::new()
            }
        };

        Ok(FortiSwitchConfigBlocks {
            system_interface,
            switch_vlan,
            switch_interface,
            physical_port,
            switch_mirror,
            snmp_community,
            snmp_sysinfo,
            interface_addresses,
        })
    }

    /// Detect hardware model by running "get system status" and comparing
    /// the version string against known product identifiers.
    async fn detect_hardware_model(&mut self) -> Vec<String> {
        self.device_hostname = None;
        let client = match self.client.as_mut() {
            Some(c) => c,
            None => return Vec::new(),
        };

        let status = client.execute_command("get system status").await;
        if let Ok(output) = &status {
            self.device_hostname = Self::parse_status_hostname(output);
        }
        match status {
            Ok(output) => {
                // The output contains a line like:
                // "Version: FortiSwitch-108F-POE v7.2.8,build0660,241119 (GA.MR8)"
                // Extract the model from this line
                let pattern = regex::Regex::new(
                    r"Version:\s*(FortiSwitch-\S+)\s+v"
                ).unwrap();
                super::traits::verify_hardware_model(
                    &output,
                    self.config.model(),
                    &pattern,
                )
            }
            Err(e) => {
                debug!("Could not get system status for model detection: {}", e);
                Vec::new()
            }
        }
    }

    /// Extract the VLAN id from a `config system interface` edit line,
    /// accepting both `edit vlan77` and `edit "vlan77"` (FortiOS quotes
    /// interface names in some config/show contexts). Duplicates the
    /// equivalent logic already inlined in `parse_management_vlan` rather
    /// than factoring it out — that function is delicate and already has
    /// extensive test coverage; a shared helper isn't worth the risk of
    /// touching it.
    fn parse_vlan_interface_edit_id(trimmed: &str) -> Option<u16> {
        if let Some(rest) = trimmed.strip_prefix("edit vlan") {
            return rest.split_whitespace().next()?.parse().ok();
        }
        if let Some(rest) = trimmed.strip_prefix("edit ") {
            let rest = rest.trim();
            if let Some(inner) = rest.strip_prefix("\"vlan").and_then(|s| s.strip_suffix('"')) {
                return inner.parse().ok();
            }
        }
        None
    }

    /// Parse every VLAN Layer-3 interface declared under `config system
    /// interface`, returning ip_config/description per VLAN id — the same
    /// block `parse_management_vlan` walks, but collecting details for every
    /// VLAN interface found, not just the one that looks like a management
    /// VLAN.
    fn parse_svi_details(&self, lines: &[&str]) -> std::collections::HashMap<u16, SviDetails> {
        let mut result = std::collections::HashMap::new();
        let mut in_system_interface = false;
        let mut nesting_depth = 0;
        let mut current_vlan_id: Option<u16> = None;
        let mut current = SviDetails::default();

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config system interface" {
                in_system_interface = true;
                nesting_depth = 1;
                continue;
            }

            if !in_system_interface {
                continue;
            }

            if trimmed.starts_with("config ") {
                nesting_depth += 1;
                continue;
            }

            if trimmed == "end" {
                nesting_depth -= 1;
                if nesting_depth == 0 {
                    if let Some(id) = current_vlan_id.take() {
                        result.insert(id, current.clone());
                    }
                    in_system_interface = false;
                }
                continue;
            }

            if nesting_depth != 1 {
                continue;
            }

            if let Some(vlan_id) = Self::parse_vlan_interface_edit_id(trimmed) {
                if let Some(prev_id) = current_vlan_id.take() {
                    result.insert(prev_id, current.clone());
                }
                current_vlan_id = Some(vlan_id);
                current = SviDetails::default();
                continue;
            }

            if current_vlan_id.is_none() {
                continue;
            }

            if let Some(desc) = trimmed.strip_prefix("set description ") {
                current.description = Some(desc.trim_matches('"').to_string());
            } else if let Some(rest) = trimmed.strip_prefix("set ip ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() == 2 {
                    current.ip_config = VlanIpConfig::Static {
                        address: parts[0].to_string(),
                        netmask: parts[1].to_string(),
                    };
                }
            } else if trimmed == "set mode dhcp" {
                current.ip_config = VlanIpConfig::Dhcp;
            } else if trimmed == "next" {
                if let Some(id) = current_vlan_id.take() {
                    result.insert(id, current.clone());
                }
                current = SviDetails::default();
            }
        }

        if let Some(id) = current_vlan_id.take() {
            result.insert(id, current);
        }

        result
    }

    /// Parse the VLAN database (`config switch vlan`) and return every VLAN
    /// id declared there. This is the only place FortiSwitch persists a
    /// VLAN's existence when it has no Layer-3 interface — VLAN names are
    /// never written to the device at all (see `generate_vlan_commands`), so
    /// a VLAN's name always comes from the desired config, never from here.
    fn parse_switch_vlan_ids(&self, lines: &[&str]) -> Vec<u16> {
        let mut ids = Vec::new();
        let mut in_block = false;
        let mut depth = 0;

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config switch vlan" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                continue;
            }

            if depth == 1 {
                if let Some(rest) = trimmed.strip_prefix("edit ") {
                    if let Ok(id) = rest.trim().trim_matches('"').parse::<u16>() {
                        ids.push(id);
                    }
                }
            }
        }

        ids
    }

    /// Parse per-port VLAN membership from `config switch interface`
    /// (description, native VLAN, allowed VLANs). `set untagged-vlans` is
    /// intentionally not parsed — `generate_port_commands` always sets it to
    /// match the native VLAN, so it carries no information `native-vlan`
    /// doesn't already have.
    fn parse_switch_interface_ports(&self, lines: &[&str]) -> std::collections::HashMap<String, PortInterfaceInfo> {
        let mut result = std::collections::HashMap::new();
        let mut in_block = false;
        let mut depth = 0;
        let mut current_port: Option<String> = None;
        let mut current = PortInterfaceInfo::default();

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config switch interface" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if depth == 0 {
                    if let Some(port_id) = current_port.take() {
                        result.insert(port_id, current.clone());
                    }
                    in_block = false;
                }
                continue;
            }

            if depth != 1 {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("edit ") {
                if let Some(prev) = current_port.take() {
                    result.insert(prev, current.clone());
                }
                current_port = Some(rest.trim().trim_matches('"').to_string());
                current = PortInterfaceInfo::default();
                continue;
            }

            if current_port.is_none() {
                continue;
            }

            if let Some(desc) = trimmed.strip_prefix("set description ") {
                current.description = Some(desc.trim_matches('"').to_string());
            } else if let Some(rest) = trimmed.strip_prefix("set native-vlan ") {
                current.native_vlan = rest.trim().parse().ok();
            } else if let Some(rest) = trimmed.strip_prefix("set allowed-vlans ") {
                current.allowed_vlans = Self::parse_vlan_list(rest);
            } else if trimmed == "next" {
                if let Some(port_id) = current_port.take() {
                    result.insert(port_id, current.clone());
                }
                current = PortInterfaceInfo::default();
            }
        }

        if let Some(port_id) = current_port.take() {
            result.insert(port_id, current);
        }

        result
    }

    /// Parse per-port physical properties from `config switch physical-port`
    /// (link status, PoE, speed/duplex).
    fn parse_physical_ports(&self, lines: &[&str]) -> std::collections::HashMap<String, PhysicalPortInfo> {
        let mut result = std::collections::HashMap::new();
        let mut in_block = false;
        let mut depth = 0;
        let mut current_port: Option<String> = None;
        let mut current = PhysicalPortInfo::default();

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config switch physical-port" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if depth == 0 {
                    if let Some(port_id) = current_port.take() {
                        result.insert(port_id, current.clone());
                    }
                    in_block = false;
                }
                continue;
            }

            if depth != 1 {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("edit ") {
                if let Some(prev) = current_port.take() {
                    result.insert(prev, current.clone());
                }
                current_port = Some(rest.trim().trim_matches('"').to_string());
                current = PhysicalPortInfo::default();
                continue;
            }

            if current_port.is_none() {
                continue;
            }

            if trimmed == "set status up" {
                current.enabled = Some(true);
            } else if trimmed == "set status down" {
                current.enabled = Some(false);
            } else if trimmed == "set poe-status enable" {
                current.poe_enabled = Some(true);
            } else if trimmed == "set poe-status disable" {
                current.poe_enabled = Some(false);
            } else if let Some(rest) = trimmed.strip_prefix("set speed ") {
                current.speed_duplex = Some(Self::parse_speed_from_fortiswitch(rest.trim()));
            } else if trimmed == "next" {
                if let Some(port_id) = current_port.take() {
                    result.insert(port_id, current.clone());
                }
                current = PhysicalPortInfo::default();
            }
        }

        if let Some(port_id) = current_port.take() {
            result.insert(port_id, current);
        }

        result
    }

    /// Merge per-port VLAN membership and physical properties into the
    /// `Port` list the diff engine expects. A port present in only one of
    /// the two blocks (shouldn't normally happen — both are written
    /// together by `generate_port_commands`) falls back to that struct's
    /// defaults for the missing half.
    ///
    /// `PhysicalPortInfo`'s fields are `Option` because FortiOS's `show`
    /// only prints settings that differ from this switch's own default —
    /// confirmed on real hardware, where `set poe-status`/`set status` never
    /// appeared at all for ports already at the (PoE-enabled, up) default.
    /// A bare `unwrap_or(false)` for `poe_enabled` would misread every such
    /// port as PoE-disabled forever, so the fallback is model-aware: `true`
    /// on a port the model itself says is PoE-capable, `false` otherwise.
    fn build_ports(
        &self,
        interfaces: std::collections::HashMap<String, PortInterfaceInfo>,
        physical: std::collections::HashMap<String, PhysicalPortInfo>,
    ) -> Vec<Port> {
        let mut port_ids: std::collections::BTreeSet<String> = interfaces.keys().cloned().collect();
        port_ids.extend(physical.keys().cloned());

        port_ids
            .into_iter()
            // `show switch interface` lists FortiSwitch's own special
            // interfaces (e.g. "internal", its CPU/management port)
            // alongside the real numbered front-panel ports — confirmed on
            // real hardware. Those aren't configurable ports at all; with
            // enforce_port_config on, treating "internal" as a stray port
            // made the diff engine want to "reset" it every single cycle.
            .filter(|interface_id| Self::is_numbered_port(interface_id))
            .map(|interface_id| {
                let iface = interfaces.get(&interface_id).cloned().unwrap_or_default();
                let phys = physical.get(&interface_id).cloned().unwrap_or_default();
                let port_id = Self::denormalize_port_id(&interface_id);

                let native = iface.native_vlan.unwrap_or(1);
                let tagged: Vec<u16> = iface
                    .allowed_vlans
                    .iter()
                    .copied()
                    .filter(|&v| v != native)
                    .collect();

                let poe_capable = self.config.model().port_supports_poe(&port_id);

                Port {
                    port_id,
                    mode: if tagged.is_empty() { PortMode::Access } else { PortMode::Trunk },
                    vlan: native,
                    tagged_vlans: tagged,
                    description: iface.description,
                    enabled: phys.enabled.unwrap_or(true),
                    poe_enabled: phys.poe_enabled.unwrap_or(poe_capable),
                    mac_notify: false,
                    speed_duplex: phys.speed_duplex.unwrap_or(crate::models::SpeedDuplex::Auto),
                    vlan_name: None,
                    tagged_vlan_refs: vec![],
                }
            })
            .collect()
    }

    /// Parse port mirror (SPAN) sessions from `config switch mirror`.
    fn parse_switch_mirrors(&self, lines: &[&str]) -> Vec<PortMirror> {
        let mut mirrors = Vec::new();
        let mut in_block = false;
        let mut depth = 0;
        let mut session_id: Option<String> = None;
        let mut dst: Option<String> = None;
        let mut ingress: Vec<String> = Vec::new();
        let mut egress: Vec<String> = Vec::new();

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config switch mirror" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if depth == 0 {
                    Self::flush_mirror(&mut session_id, &mut dst, &mut ingress, &mut egress, &mut mirrors);
                    in_block = false;
                }
                continue;
            }

            if depth != 1 {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("edit ") {
                Self::flush_mirror(&mut session_id, &mut dst, &mut ingress, &mut egress, &mut mirrors);
                session_id = Some(rest.trim().trim_matches('"').to_string());
                continue;
            }

            if session_id.is_none() {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("set dst ") {
                dst = Some(rest.trim().trim_matches('"').to_string());
            } else if let Some(rest) = trimmed.strip_prefix("set src-ingress ") {
                ingress = rest.split_whitespace().map(|s| s.trim_matches('"').to_string()).collect();
            } else if let Some(rest) = trimmed.strip_prefix("set src-egress ") {
                egress = rest.split_whitespace().map(|s| s.trim_matches('"').to_string()).collect();
            } else if trimmed == "next" {
                Self::flush_mirror(&mut session_id, &mut dst, &mut ingress, &mut egress, &mut mirrors);
            }
        }

        Self::flush_mirror(&mut session_id, &mut dst, &mut ingress, &mut egress, &mut mirrors);

        mirrors
    }

    /// Emit one `PortMirror` from an in-progress mirror-session edit block,
    /// if it has both a destination and at least one source direction, then
    /// reset the per-session accumulators for the next `edit`.
    fn flush_mirror(
        session_id: &mut Option<String>,
        dst: &mut Option<String>,
        ingress: &mut Vec<String>,
        egress: &mut Vec<String>,
        mirrors: &mut Vec<PortMirror>,
    ) {
        if let (Some(id), Some(d)) = (session_id.take(), dst.take()) {
            if !ingress.is_empty() || !egress.is_empty() {
                let direction = match (!ingress.is_empty(), !egress.is_empty()) {
                    (true, true) => MirrorDirection::Both,
                    (true, false) => MirrorDirection::Rx,
                    (false, true) => MirrorDirection::Tx,
                    (false, false) => MirrorDirection::Both,
                };
                let source_ports = if !ingress.is_empty() { ingress.clone() } else { egress.clone() };
                mirrors.push(PortMirror {
                    session_id: id,
                    source_ports: source_ports.iter().map(|p| Self::denormalize_port_id(p)).collect(),
                    destination_port: Self::denormalize_port_id(&d),
                    direction,
                });
            }
        }
        ingress.clear();
        egress.clear();
    }

    /// Parse SNMP communities, trap receivers, and enabled trap events from
    /// `config system snmp community`.
    ///
    /// A community's `config hosts` table serves two purposes on FortiOS: trap
    /// destinations and the managers allowed to query. Which one it is follows
    /// from the trap status: a community with both `trap-v1-status` and
    /// `trap-v2c-status` disabled (how this service writes a community with
    /// `allowed_hosts`) has an allow-list; otherwise the hosts are trap
    /// receivers. Hosts are collected per community because `set name` can
    /// come after the `config hosts` block in FortiOS's output.
    fn parse_snmp_community(&self, lines: &[&str]) -> Option<SnmpConfig> {
        let mut communities = Vec::new();
        let mut trap_receivers = Vec::new();
        let mut enabled_traps: Vec<TrapType> = Vec::new();

        let mut in_block = false;
        let mut depth = 0;
        let mut in_community = false;
        let mut community_name: Option<String> = None;
        let mut in_hosts = false;
        let mut current_host: Option<String> = None;
        let mut hosts: Vec<String> = Vec::new();
        let mut trap_v1_disabled = false;
        let mut trap_v2c_disabled = false;

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config system snmp community" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed == "config hosts" {
                in_hosts = true;
                depth += 1;
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if in_hosts && depth == 1 {
                    in_hosts = false;
                    continue;
                }
                if depth == 0 {
                    in_block = false;
                }
                continue;
            }

            if in_hosts {
                if trimmed.starts_with("edit ") {
                    // `show` leaves out defaults, and 0.0.0.0 0.0.0.0 is the
                    // default address: an entry with no `set ip` is any-host.
                    current_host = Some("0.0.0.0 0.0.0.0".to_string());
                } else if let Some(rest) = trimmed.strip_prefix("set ip ") {
                    current_host = Some(rest.trim().to_string());
                } else if trimmed == "next" {
                    if let Some(host) = current_host.take() {
                        hosts.push(host);
                    }
                }
                continue;
            }

            if depth != 1 {
                continue;
            }

            if trimmed.starts_with("edit ") {
                in_community = true;
                community_name = None;
                hosts.clear();
                trap_v1_disabled = false;
                trap_v2c_disabled = false;
                continue;
            }

            if !in_community {
                continue;
            }

            if let Some(name) = trimmed.strip_prefix("set name ") {
                community_name = Some(name.trim_matches('"').to_string());
            } else if let Some(rest) = trimmed.strip_prefix("set events ") {
                enabled_traps = rest
                    .split_whitespace()
                    .filter_map(Self::parse_trap_type_from_fortiswitch)
                    .collect();
            } else if trimmed == "set trap-v1-status disable" {
                trap_v1_disabled = true;
            } else if trimmed == "set trap-v2c-status disable" {
                trap_v2c_disabled = true;
            } else if trimmed == "next" {
                if let Some(name) = community_name.take() {
                    let mut community = SnmpCommunity::new(name.clone(), SnmpAccess::default());
                    if trap_v1_disabled && trap_v2c_disabled {
                        community.allowed_hosts = hosts
                            .iter()
                            .filter_map(|h| {
                                let mut parts = h.split_whitespace();
                                let addr = parts.next()?;
                                match parts.next() {
                                    Some(mask) => crate::allowed_hosts::host_from_fortios(addr, mask),
                                    None => crate::models::AllowedHost::try_from(addr.to_string()).ok(),
                                }
                            })
                            .collect();
                    } else {
                        for host in hosts.drain(..) {
                            // `show` prints "<ip> <mask>"; a single host is configured
                            // (and compared) as the bare address.
                            let host = host
                                .strip_suffix(" 255.255.255.255")
                                .map(str::to_string)
                                .unwrap_or(host);
                            trap_receivers.push(SnmpTrapReceiver {
                                host,
                                community: name.clone(),
                                version: None,
                            });
                        }
                    }
                    communities.push(community);
                }
                in_community = false;
            }
        }

        if communities.is_empty() && trap_receivers.is_empty() {
            return None;
        }

        Some(SnmpConfig { communities, trap_receivers, enabled_traps, reads: None })
    }

    /// Map each SNMP community's name to its numeric `edit <N>` index in
    /// `config system snmp community`. A sibling of `parse_snmp_community`
    /// (same block walk, duplicated rather than factored in) so removal
    /// commands can `delete <index>` — FortiOS's own index, not the name —
    /// without touching that already real-hardware-verified parser.
    fn parse_snmp_community_indices(lines: &[&str]) -> std::collections::HashMap<String, u16> {
        let mut indices = std::collections::HashMap::new();
        let mut in_block = false;
        let mut depth = 0;
        let mut in_hosts = false;
        let mut current_index: Option<u16> = None;

        for line in lines {
            let trimmed = line.trim();

            if trimmed == "config system snmp community" {
                in_block = true;
                depth = 1;
                continue;
            }

            if !in_block {
                continue;
            }

            if trimmed == "config hosts" {
                in_hosts = true;
                depth += 1;
                continue;
            }

            if trimmed.starts_with("config ") {
                depth += 1;
                continue;
            }

            if trimmed == "end" {
                depth -= 1;
                if in_hosts && depth == 1 {
                    in_hosts = false;
                }
                if depth == 0 {
                    in_block = false;
                }
                continue;
            }

            if in_hosts || depth != 1 {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("edit ") {
                current_index = rest.trim().parse().ok();
                continue;
            }

            if let Some(name) = trimmed.strip_prefix("set name ") {
                if let Some(idx) = current_index {
                    indices.insert(name.trim_matches('"').to_string(), idx);
                }
            } else if trimmed == "next" {
                current_index = None;
            }
        }

        indices
    }

    /// Reverse of `convert_trap_type_to_fortiswitch`.
    fn parse_trap_type_from_fortiswitch(s: &str) -> Option<TrapType> {
        match s {
            "mac-notify" => Some(TrapType::MacNotify),
            "link-up-down" => Some(TrapType::LinkChange),
            "all" => Some(TrapType::All),
            _ => None,
        }
    }

    /// Reverse of `convert_speed_to_fortiswitch`.
    fn parse_speed_from_fortiswitch(s: &str) -> SpeedDuplex {
        match s {
            "10half" => SpeedDuplex::TenHalf,
            "10full" => SpeedDuplex::TenFull,
            "100half" => SpeedDuplex::HundredHalf,
            "100full" => SpeedDuplex::HundredFull,
            "1000full" => SpeedDuplex::ThousandFull,
            "10000full" => SpeedDuplex::TenGFull,
            _ => SpeedDuplex::Auto,
        }
    }

    /// Reverse of `normalize_port_id`: `port1` -> `1`. Anything without the
    /// `port` prefix is returned unchanged.
    fn denormalize_port_id(interface: &str) -> String {
        interface.strip_prefix("port").unwrap_or(interface).to_string()
    }

    /// Whether an interface name from `show switch interface`/`show switch
    /// physical-port` is a real numbered front-panel port (`port1`,
    /// `port24`, ...) rather than one of FortiSwitch's own special
    /// interfaces (e.g. `internal`, its CPU/management port — confirmed
    /// present in that same listing on real hardware).
    fn is_numbered_port(interface: &str) -> bool {
        interface.strip_prefix("port")
            .map(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false)
    }

    /// Parse a FortiOS VLAN list, expanding `a-b` ranges. Confirmed on real
    /// hardware (FortiSwitch 124F-FPOE): `show switch interface` compresses
    /// `allowed-vlans` into comma-separated ranges, e.g. `42,101-104,501` —
    /// a bare whitespace split parses that as one invalid token and silently
    /// drops the entire list. The write side (`generate_port_commands`)
    /// instead space-separates individual ids; both forms are accepted here.
    fn parse_vlan_list(s: &str) -> Vec<u16> {
        s.split(|c: char| c == ',' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .flat_map(|part| {
                if let Some((start, end)) = part.split_once('-') {
                    if let (Ok(start), Ok(end)) = (start.trim().parse::<u16>(), end.trim().parse::<u16>()) {
                        return (start..=end).collect::<Vec<u16>>();
                    }
                }
                part.trim().parse::<u16>().ok().into_iter().collect()
            })
            .collect()
    }

    /// Reset ports to default state (disabled, VLAN 1, access mode, no description)
    /// Commands that put unconfigured ports back to a default, disabled state.
    /// VLAN settings live in `switch interface`; up/down and PoE are
    /// `switch physical-port` settings (FortiOS has no `set admin`).
    fn generate_reset_commands(&self, port_ids: &[String]) -> Vec<String> {
        let mut commands = vec!["config switch interface".to_string()];
        for port_id in port_ids {
            commands.push(format!("edit {}", self.normalize_port_id(port_id)));
            commands.push("unset description".to_string());  // Remove description
            commands.push("set native-vlan 1".to_string());  // Set to default VLAN
            commands.push("set allowed-vlans 1".to_string());  // Only allow default VLAN
            commands.push("set default-cos 0".to_string());  // Reset CoS
            commands.push("next".to_string());
        }
        commands.push("end".to_string());

        commands.push("config switch physical-port".to_string());
        for port_id in port_ids {
            commands.push(format!("edit {}", self.normalize_port_id(port_id)));
            commands.push("set status down".to_string());  // Disable the port
            if self.config.model().port_supports_poe(port_id) {
                commands.push("set poe-status enable".to_string());  // Back to the default
            }
            commands.push("next".to_string());
        }
        commands.push("end".to_string());
        commands
    }

    async fn reset_ports(&mut self, port_ids: &[String]) -> Result<ConfigResult, VendorError> {
        debug!("Resetting {} unconfigured ports to default state", port_ids.len());
        let commands = self.generate_reset_commands(port_ids);

        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Reset {} ports to default state", port_ids.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    /// Configure mirror destination ports with baseline settings (VLAN 1, enabled).
    async fn configure_mirror_dest_ports(&mut self, port_ids: &[String]) -> Result<ConfigResult, VendorError> {
        let mut commands = vec!["config switch physical-port".to_string()];

        for port_id in port_ids {
            let interface = self.normalize_port_id(port_id);
            debug!("  Configuring mirror dest port {} with baseline settings", port_id);

            commands.push(format!("edit {}", interface));
            commands.push("set status up".to_string());
            commands.push("next".to_string());
        }

        commands.push("end".to_string());

        let client = self
            .client
            .as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        let _outputs = client
            .execute_commands(&commands)
            .await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Configured {} mirror destination ports with baseline settings", port_ids.len()),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    /// Write the device hostname (`config system global`).
    async fn configure_hostname(&mut self, name: &str) -> Result<ConfigResult, VendorError> {
        let commands = Self::generate_hostname_commands(name).ok_or_else(|| {
            VendorError::ValidationError(format!("{:?} is not a hostname FortiOS accepts", name))
        })?;
        info!("Setting the switch hostname to {}", name);

        let client = self.client.as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;
        client.execute_commands(&commands).await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Set hostname to {}", name),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    /// Configure management VLAN on FortiSwitch
    /// This creates a VLAN interface with allowaccess for management services
    async fn configure_management_vlan(&mut self, vlan_id: u16) -> Result<ConfigResult, VendorError> {
        info!("Configuring FortiSwitch management VLAN: {}", vlan_id);

        // Find the VLAN configuration to get IP settings
        let vlan_config = self.config.vlans.iter()
            .find(|v| v.id == vlan_id)
            .ok_or_else(|| VendorError::ValidationError(
                format!("Management VLAN {} not found in VLAN configuration", vlan_id)
            ))?;

        let mut commands = vec![
            "config system interface".to_string(),
            format!("edit vlan{}", vlan_id),
            format!("set vlanid {}", vlan_id),
            format!("set description \"{}\"", MANAGEMENT_VLAN_DESCRIPTION),
            "set type vlan".to_string(),
            "set interface internal".to_string(),
        ];

        // Configure IP address based on VLAN IP configuration
        match &vlan_config.ip_config {
            VlanIpConfig::Static { address, netmask } => {
                commands.push(format!("set ip {} {}", address, netmask));
                info!("  Configured static IP: {} {}", address, netmask);
            }
            VlanIpConfig::Dhcp => {
                commands.push("set mode dhcp".to_string());
                info!("  Configured DHCP for management VLAN");
            }
            VlanIpConfig::None => {
                warn!("  Management VLAN {} has no IP configuration - switch may not be reachable", vlan_id);
            }
        }

        // Set allowaccess for management services (ping, https, ssh, snmp)
        commands.push(format!("set allowaccess {}", MANAGEMENT_ALLOWACCESS));

        commands.push("next".to_string());
        commands.push("end".to_string());

        let client = self.client.as_mut()
            .ok_or_else(|| VendorError::SshError("Not connected".to_string()))?;

        client.execute_commands(&commands).await
            .map_err(|e| VendorError::CommandError(e.to_string()))?;

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: format!("Configured management VLAN {} with allowaccess", vlan_id),
            commands_executed: commands,
            timestamp: chrono::Utc::now(),
        })
    }

    /// Remove management VLAN configuration on FortiSwitch
    /// This removes the VLAN interface
    async fn remove_management_vlan(&mut self) -> Result<ConfigResult, VendorError> {
        info!("Removing FortiSwitch management VLAN configuration");

        // Since we don't know which VLAN was the management VLAN without parsing state,
        // we can't remove a specific interface. For now, return a warning.
        // A proper implementation would parse the current state first.

        warn!("FortiSwitch management VLAN removal requires knowing which VLAN to remove");
        warn!("This operation should be implemented after state parsing is complete");

        Ok(ConfigResult {
            switch: self.config.hostname().to_string(),
            success: true,
            message: "Management VLAN removal not fully implemented for FortiSwitch".to_string(),
            commands_executed: vec![],
            timestamp: chrono::Utc::now(),
        })
    }
}

/// Detect FortiOS's own CLI failure markers (found live: real S124FF
/// firmware rejecting the wrong command name), so a rejected/malformed
/// command surfaces as a real error instead of parsing to a false empty
/// success.
fn is_command_rejected(raw: &str) -> bool {
    raw.contains("command parse error") || raw.contains("Command fail. Return code")
}

/// Per-port PoE power from `get switch poe inline` (the only place a FortiSwitch
/// reports watts: its SNMP agent has none). Rows are
/// `portN <Enabled|Disabled> <state> <max W> <consumption W> <priority> <class>`.
/// The state can be more than one word (seen as shifted columns on a 124F), so
/// the watts are the first two adjacent numbers, not fixed positions.
pub fn parse_poe_inline_power(output: &str) -> Vec<crate::models::PoePortPower> {
    output
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let port = f.first()?;
            port.strip_prefix("port")?.parse::<u32>().ok()?;
            let enabled = match *f.get(1)? {
                "Enabled" => true,
                "Disabled" => false,
                _ => return None,
            };
            let watts = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok());
            let max = (3..f.len()).find(|&i| watts(i).is_some() && watts(i + 1).is_some());
            Some(crate::models::PoePortPower {
                port_id: port.to_string(),
                enabled,
                state: f.get(2).map(|s| s.to_string()),
                reserved_watts: max.and_then(watts),
                draw_watts: if enabled { max.and_then(|i| watts(i + 1)) } else { Some(0.0) },
                class: max.and_then(|i| f.get(i + 3)).and_then(|v| v.parse().ok()),
            })
        })
        .collect()
}

/// The PoE setting of every port from `get switch poe inline` (the live
/// state: the SNMP agent of the same switch lags 30 s behind it), keyed by
/// port number. Rows are `portN <Enabled|Disabled> <state> ...`.
pub fn parse_poe_inline_settings(output: &str) -> std::collections::HashMap<String, bool> {
    parse_poe_inline_power(output)
        .into_iter()
        .filter_map(|p| Some((p.port_id.strip_prefix("port")?.to_string(), p.enabled)))
        .collect()
}

/// Parse `get switch physical-port` output into structured per-port status.
///
/// Confirmed live against real S124FF firmware (IT-02876-sw1, via
/// provision@'s integration testing): each port is a `== [ <name> ]`
/// header line followed by ONE line with all fields space-separated, e.g.
/// `name: port1    egress-drop-mode: enabled    link-status: up (100Mbps
/// full-duplex)   status: up`. When link is down, the parenthesized
/// speed/duplex is simply absent (`link-status: down   status: up`). The
/// `internal` management interface has a shorter line (no
/// egress-drop-mode/status fields). No `poe-status` field appears in this
/// output at all — PoE status may need a separate command; `poe_status`
/// stays `None` here.
///
/// Falls back to an older key-per-line block format (`name :` starting a
/// block, followed by separate `link-status :` / `speed :` / `duplex :` /
/// `poe-status :` lines) if no single-line entries are found — that shape
/// was this parser's original guess, based on a documented `edit portN` /
/// `get` example; kept in case some other firmware/mode uses it.
fn parse_port_status(raw: &str) -> Vec<PortStatusEntry> {
    let single_line = parse_port_status_single_line(raw);
    if !single_line.is_empty() {
        return single_line;
    }
    parse_port_status_block_format(raw)
}

/// Real confirmed format: `name: <id> ... link-status: up (<speed>Mbps
/// <duplex>-duplex)|down ...` all on one line.
fn parse_port_status_single_line(raw: &str) -> Vec<PortStatusEntry> {
    raw.lines()
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let name_pos = tokens.iter().position(|t| *t == "name:")?;
            let port_id = (*tokens.get(name_pos + 1)?).to_string();

            let link_status_pos = tokens.iter().position(|t| *t == "link-status:")?;
            let link_status = tokens
                .get(link_status_pos + 1)
                .map(|v| v.to_string());

            // Speed/duplex only present when link is up, parenthesized
            // right after the "up" token: "(100Mbps" "full-duplex)".
            let mut speed = None;
            let mut duplex = None;
            if let Some(speed_tok) = tokens
                .iter()
                .find(|t| t.starts_with('(') && t.ends_with("Mbps"))
            {
                speed = Some(
                    speed_tok
                        .trim_start_matches('(')
                        .trim_end_matches("Mbps")
                        .to_string(),
                );
                if let Some(pos) = tokens.iter().position(|t| t == speed_tok) {
                    if let Some(duplex_tok) = tokens.get(pos + 1) {
                        duplex = Some(
                            duplex_tok
                                .trim_end_matches(')')
                                .trim_end_matches("-duplex")
                                .to_string(),
                        );
                    }
                }
            }

            let poe_status = tokens
                .iter()
                .position(|t| *t == "poe-status:")
                .and_then(|i| tokens.get(i + 1))
                .map(|v| v.to_string());

            Some(PortStatusEntry {
                port_id,
                link_status,
                speed,
                duplex,
                poe_status,
                poe_admin: None,
                poe_class: None,
                poe_counters: None,
            })
        })
        .collect()
}

/// Original guessed format, kept as a fallback — see `parse_port_status`'s
/// doc comment.
fn parse_port_status_block_format(raw: &str) -> Vec<PortStatusEntry> {
    fn extract_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
        let rest = line.trim().strip_prefix(key)?;
        rest.trim_start().strip_prefix(':').map(|v| v.trim())
    }

    let mut entries = Vec::new();
    let mut current: Option<PortStatusEntry> = None;

    for line in raw.lines() {
        if let Some(name) = extract_field(line, "name") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(PortStatusEntry {
                port_id: name.to_string(),
                ..Default::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(v) = extract_field(line, "link-status") {
            entry.link_status = Some(v.to_string());
        } else if let Some(v) = extract_field(line, "speed") {
            entry.speed = Some(v.to_string());
        } else if let Some(v) = extract_field(line, "duplex") {
            entry.duplex = Some(v.to_string());
        } else if let Some(v) = extract_field(line, "poe-status") {
            entry.poe_status = Some(v.to_string());
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }

    entries
}

/// Parse `diagnose switch mac-address list` output into structured entries.
///
/// Confirmed live against real S124FF firmware (IT-02876-sw1, via
/// provision@'s integration testing): each line is labeled key-value
/// tokens, e.g. `MAC: 00:08:7b:20:c6:ff\tVLAN: 101 Port: port2(port-id 2)`.
/// The port label's value carries both the interface name and a
/// parenthesized numeric port-id (`port2(port-id 2)`, split across two
/// whitespace tokens by the `(port-id ` gap) — callers matching against
/// this codebase's own port-id conventions (e.g. `"1".."6"` port ranges)
/// need the bare number, not `port2(port-id`, so that's what's extracted.
/// Falls back to the plain whitespace-table format (the original guess,
/// kept in case some other firmware/mode differs) if no `MAC:` label is
/// found on a line.
fn parse_mac_table(raw: &str) -> Vec<MacTableEntry> {
    fn looks_like_mac(token: &str) -> bool {
        let parts: Vec<&str> = token.split(':').collect();
        parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
    }

    /// Extract the bare numeric port-id from a `Port:`/`Trunk:` label's
    /// value tokens. Handles both `port2(port-id 2)` (numeric id in the
    /// following token, parenthesized) and a plain `5` with no parens.
    fn extract_port_id(tokens: &[&str], label_pos: usize) -> Option<String> {
        let value = *tokens.get(label_pos + 1)?;
        if value.contains("port-id") {
            tokens
                .get(label_pos + 2)
                .map(|n| n.trim_end_matches(')').to_string())
        } else {
            Some(value.trim_end_matches(')').to_string())
        }
    }

    raw.lines()
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();

            // Format 1: labeled key-value tokens.
            if let Some(mac_pos) = tokens.iter().position(|t| *t == "MAC:") {
                let mac = *tokens.get(mac_pos + 1)?;
                if looks_like_mac(mac) {
                    let vlan_id = tokens
                        .iter()
                        .position(|t| *t == "VLAN:")
                        .and_then(|i| tokens.get(i + 1))
                        .and_then(|v| v.parse::<u16>().ok());
                    let port_id = tokens
                        .iter()
                        .position(|t| *t == "PORT:" || *t == "Port:" || *t == "Trunk:")
                        .and_then(|i| extract_port_id(&tokens, i));
                    if let Some(port_id) = port_id {
                        return Some(MacTableEntry {
                            mac_address: mac.to_string(),
                            vlan_id,
                            port_id,
                        });
                    }
                }
            }

            // Format 2: plain whitespace-separated table.
            let mac = *tokens.first()?;
            if !looks_like_mac(mac) {
                return None;
            }
            let vlan_id = tokens.get(1).and_then(|v| v.parse::<u16>().ok());
            let port_id = tokens.get(2)?.to_string();
            Some(MacTableEntry {
                mac_address: mac.to_string(),
                vlan_id,
                port_id,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RuntimeConfig;
    use crate::models::{
        SnmpAccess, SnmpCommunity, SnmpConfig, SpeedDuplex, SnmpTrapReceiver, TrapType,
        VlanIpConfig,
    };

    fn create_test_config() -> SwitchConfig {
        use crate::models::{ConnectionType, Credentials, SwitchModel};

        SwitchConfig {
            id: "test-fortiswitch".to_string(),
            hostname: Some("fortiswitch-test".to_string()),
            model: Some(SwitchModel::Fortiswitch124F_FPOE),
            management_ip: Some("192.168.1.100".to_string()),
            credentials: Some(Credentials {
                username: "admin".to_string(),
                password: Some("adminadmin".to_string()),
                ssh_key_path: None,
                port: 22,
                connection_type: ConnectionType::Serial,
                serial_device: Some("/dev/ttyUSB0".to_string()),
                baud_rate: 115200,
                jump_hosts: None,
                enable_secret: None,
            }),
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            validation: None,
            vendor_specific: std::collections::HashMap::new(),
            management_vlan: None,
            settings: crate::config::Settings::default(),
        }
    }

    fn create_test_switch() -> FortiswitchSwitch {
        FortiswitchSwitch::new(create_test_config(), RuntimeConfig::default(), false)
    }

    // ========== Port ID Normalization Tests ==========

    #[test]
    fn test_normalize_port_id_simple() {
        let switch = create_test_switch();
        assert_eq!(switch.normalize_port_id("1"), "port1");
        assert_eq!(switch.normalize_port_id("24"), "port24");
    }

    #[test]
    fn test_normalize_port_id_already_normalized() {
        let switch = create_test_switch();
        assert_eq!(switch.normalize_port_id("port1"), "port1");
        assert_eq!(switch.normalize_port_id("port24"), "port24");
    }

    #[test]
    fn test_normalize_port_id_cisco_format() {
        let switch = create_test_switch();
        assert_eq!(switch.normalize_port_id("GigabitEthernet1/0/1"), "port1");
        assert_eq!(switch.normalize_port_id("1/0/24"), "port24");
    }

    // ========== PoE Reset Command Tests ==========

    #[test]
    fn test_poe_disable_commands() {
        let switch = create_test_switch();
        let cmds = switch.poe_disable_commands("5");
        assert_eq!(cmds, vec![
            "config switch physical-port",
            "edit port5",
            "set poe-status disable",
            "next",
            "end",
        ]);
    }

    #[test]
    fn test_poe_enable_commands() {
        let switch = create_test_switch();
        let cmds = switch.poe_enable_commands("5");
        assert_eq!(cmds, vec![
            "config switch physical-port",
            "edit port5",
            "set poe-status enable",
            "next",
            "end",
        ]);
    }

    #[test]
    fn test_poe_commands_normalize_port_id() {
        let switch = create_test_switch();
        let cmds = switch.poe_disable_commands("GigabitEthernet1/0/5");
        assert_eq!(cmds[1], "edit port5");
    }

    // ========== MAC Address Table Parsing Tests ==========

    #[test]
    fn test_parse_mac_table_basic() {
        let raw = "MAC                VLAN  PORT\n\
                    00:11:22:33:44:55  101   port1\n\
                    aa:bb:cc:dd:ee:ff  101   port2\n";
        let entries = parse_mac_table(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].mac_address, "00:11:22:33:44:55");
        assert_eq!(entries[0].vlan_id, Some(101));
        assert_eq!(entries[0].port_id, "port1");
        assert_eq!(entries[1].mac_address, "aa:bb:cc:dd:ee:ff");
        assert_eq!(entries[1].port_id, "port2");
    }

    #[test]
    fn test_parse_mac_table_skips_non_mac_lines() {
        let raw = "some banner text\n\
                    ------- ---- ----\n\
                    00:11:22:33:44:55  101   port1\n\
                    \n";
        let entries = parse_mac_table(raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].mac_address, "00:11:22:33:44:55");
    }

    #[test]
    fn test_parse_mac_table_empty_input() {
        assert!(parse_mac_table("").is_empty());
    }

    #[test]
    fn test_parse_mac_table_labeled_format() {
        // FortiGate-managed mode's documented output shape
        // (diagnose switch-controller switch-info mac-table) with a bare
        // numeric port value (no parens) -- kept as a secondary shape this
        // parser also handles, distinct from the parenthesized
        // "port2(port-id 2)" shape confirmed live below.
        let raw = "Managed Switch : S124FFTF24000746 0\n\
                    MAC: e0:23:ff:fc:bc:07  VLAN: 3 PORT: 5\n\
                    MAC: aa:bb:cc:dd:ee:ff  VLAN: 101 Trunk: 7\n";
        let entries = parse_mac_table(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].mac_address, "e0:23:ff:fc:bc:07");
        assert_eq!(entries[0].vlan_id, Some(3));
        assert_eq!(entries[0].port_id, "5");
        assert_eq!(entries[1].mac_address, "aa:bb:cc:dd:ee:ff");
        assert_eq!(entries[1].port_id, "7");
    }

    #[test]
    fn test_parse_mac_table_confirmed_real_hardware_format() {
        // Exact lines from real S124FF firmware output (IT-02876-sw1),
        // reported live by provision@: tab between MAC and VLAN, and the
        // port value split across two tokens as "portN(port-id" + "N)".
        // The bare numeric port-id (matching this codebase's own port-id
        // conventions, e.g. "1".."6" port ranges) must be extracted, not
        // the "portN(port-id" label token.
        let raw = "MAC: 00:08:7b:20:c6:92\tVLAN: 101 Port: port1(port-id 1)\n\
                    MAC: 00:08:7b:20:c6:ff\tVLAN: 101 Port: port2(port-id 2)\n";
        let entries = parse_mac_table(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].mac_address, "00:08:7b:20:c6:92");
        assert_eq!(entries[0].vlan_id, Some(101));
        assert_eq!(entries[0].port_id, "1");
        assert_eq!(entries[1].mac_address, "00:08:7b:20:c6:ff");
        assert_eq!(entries[1].vlan_id, Some(101));
        assert_eq!(entries[1].port_id, "2");
    }

    #[test]
    fn test_parse_mac_table_rejects_command_error_output() {
        // The exact failure real hardware returned for "get switch
        // mac-address list" (the wrong command, since replaced by
        // "diagnose switch mac-address list") -- must not be misparsed as
        // data.
        let raw = "get switch mac-address list\r\r\n\r\ncommand parse error before 'mac-address'\r\nCommand fail. Return code -61\r\n\r\nS124FFTF24000746 # ";
        assert!(parse_mac_table(raw).is_empty());
    }

    #[test]
    fn test_is_command_rejected_detects_real_failure_output() {
        let raw = "get switch mac-address list\r\r\n\r\ncommand parse error before 'mac-address'\r\nCommand fail. Return code -61\r\n\r\nS124FFTF24000746 # ";
        assert!(is_command_rejected(raw));
    }

    #[test]
    fn poe_inline_power_is_read_per_port() {
        let raw = "Interface   Status    State             Max-Power(W)   Power-consumption(W)   Priority   Class   Error\r\n\
------------------------------------------------------------------------------------------------------------\r\n\
port1       Enabled   Searching         0.00           0.00                   Low        0       \r\n\
port2       Disabled  Disabled          0.00           0.00                   Low        0       \r\n\
port3       Enabled   Delivering        15.40          3.90                   Low        2       \r\n\r\nS108FPTV21002683 # ";
        let power = parse_poe_inline_power(raw);
        assert_eq!(power.len(), 3, "{power:?}");
        assert_eq!(power[2].port_id, "port3");
        assert_eq!((power[2].enabled, power[2].state.as_deref(), power[2].class), (true, Some("Delivering"), Some(2)));
        assert_eq!((power[2].reserved_watts, power[2].draw_watts), (Some(15.4), Some(3.9)));
        assert!(!power[1].enabled);
    }

    #[test]
    fn poe_inline_power_reads_the_columns_after_a_two_word_state() {
        // Not a recording: built from the 124F symptom (reserved and class null,
        // draw equal to Max-Power), which a two-word state produces.
        let raw = "Interface   Status    State             Max-Power(W)   Power-consumption(W)   Priority   Class   Error\r\n\
port1       Enabled   Delivering Power  16.20          3.90                   Low        3       \r\n\
port2       Disabled  Delivering Power  16.20          3.90                   Low        3       \r\n";
        let power = parse_poe_inline_power(raw);
        assert_eq!(power[0].state.as_deref(), Some("Delivering"));
        assert_eq!((power[0].reserved_watts, power[0].draw_watts, power[0].class), (Some(16.2), Some(3.9), Some(3)));
        assert_eq!(power[1].draw_watts, Some(0.0), "a disabled port draws nothing");
    }

    #[test]
    fn poe_inline_settings_are_read_from_the_real_108f_output() {
        // Recorded from a FortiSwitch 108F-POE (7.2.8); port2 had just been disabled.
        let raw = "get switch poe inline\r\nUnit Power Budget: 65.00W\r\nUnit Power Consumption: 0.00W\r\n\r\n\
Interface   Status    State             Max-Power(W)   Power-consumption(W)   Priority   Class   Error\r\n\
------------------------------------------------------------------------------------------------------------\r\n\
port1       Enabled   Searching         0.00           0.00                   Low        0       \r\n\
port2       Disabled  Disabled          0.00           0.00                   Low        0       \r\n\
port3       Enabled   Delivering        4.20           3.90                   Low        2       \r\n\r\nS108FPTV21002683 # ";
        let settings = parse_poe_inline_settings(raw);
        assert_eq!(settings.len(), 3, "{settings:?}");
        assert!(settings["1"]);
        assert!(!settings["2"]);
        assert!(settings["3"]);
        assert!(parse_poe_inline_settings("command parse error before 'poe'").is_empty());
    }

    #[test]
    fn test_is_command_rejected_false_on_normal_output() {
        let raw = "MAC: e0:23:ff:fc:bc:07  VLAN: 3 PORT: 5\n";
        assert!(!is_command_rejected(raw));
    }

    // ========== Port Status Parsing Tests ==========

    #[test]
    fn test_parse_port_status_confirmed_real_hardware_format() {
        // Exact raw_output reported live by provision@ against IT-02876-sw1
        // (S124FF firmware), trimmed to a few representative ports:
        // link-up-with-speed/duplex, link-down, and the trailing shorter
        // "internal" management-interface line.
        let raw = "get switch physical-port\r\r\n\
                    == [ port1 ]\r\n\
                    name: port1    egress-drop-mode: enabled    link-status: up (100Mbps full-duplex)   status: up    \r\n\
                    == [ port2 ]\r\n\
                    name: port2    egress-drop-mode: enabled    link-status: up (100Mbps full-duplex)   status: up    \r\n\
                    == [ port3 ]\r\n\
                    name: port3    egress-drop-mode: enabled    link-status: down   status: up    \r\n\
                    == [ internal ]\r\n\
                    name: internal    link-status: up (1000Mbps full-duplex)   \r\n\
                    \r\n\
                    S124FFTF24000746 # ";
        let entries = parse_port_status(raw);
        assert_eq!(entries.len(), 4);

        assert_eq!(entries[0].port_id, "port1");
        assert_eq!(entries[0].link_status.as_deref(), Some("up"));
        assert_eq!(entries[0].speed.as_deref(), Some("100"));
        assert_eq!(entries[0].duplex.as_deref(), Some("full"));
        assert_eq!(entries[0].poe_status, None); // not present in this output

        assert_eq!(entries[2].port_id, "port3");
        assert_eq!(entries[2].link_status.as_deref(), Some("down"));
        assert_eq!(entries[2].speed, None);
        assert_eq!(entries[2].duplex, None);

        assert_eq!(entries[3].port_id, "internal");
        assert_eq!(entries[3].link_status.as_deref(), Some("up"));
        assert_eq!(entries[3].speed.as_deref(), Some("1000"));
        assert_eq!(entries[3].duplex.as_deref(), Some("full"));
    }

    #[test]
    fn test_parse_port_status_falls_back_to_block_format() {
        // The original guessed key-per-line format (unconfirmed against
        // any real firmware) -- kept as a fallback in case some other
        // firmware/mode uses it. Single-line extraction must find nothing
        // here (no "name:"-attached token) before this path is tried.
        let raw = "name : port1\n\
                    description : (null)\n\
                    link-status : up\n\
                    speed : 1000\n\
                    duplex : full\n\
                    poe-status : delivering\n\
                    name : port2\n\
                    description : (null)\n\
                    link-status : down\n\
                    speed : 0\n\
                    duplex : none\n\
                    poe-status : disabled\n";
        let entries = parse_port_status(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].port_id, "port1");
        assert_eq!(entries[0].link_status.as_deref(), Some("up"));
        assert_eq!(entries[0].speed.as_deref(), Some("1000"));
        assert_eq!(entries[0].duplex.as_deref(), Some("full"));
        assert_eq!(entries[0].poe_status.as_deref(), Some("delivering"));
        assert_eq!(entries[1].port_id, "port2");
        assert_eq!(entries[1].link_status.as_deref(), Some("down"));
    }

    #[test]
    fn test_parse_port_status_block_format_ignores_unrecognized_keys() {
        let raw = "name : port5\n\
                    flow-control : both\n\
                    lldp-transmit : disable\n\
                    max-frame-size : 16360\n\
                    link-status : up\n";
        let entries = parse_port_status(raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].link_status.as_deref(), Some("up"));
        assert_eq!(entries[0].speed, None);
    }

    #[test]
    fn test_parse_port_status_empty_input() {
        assert!(parse_port_status("").is_empty());
    }

    // ========== Speed Conversion Tests ==========

    #[test]
    fn test_convert_speed_to_fortiswitch() {
        let switch = create_test_switch();
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::Auto),
            "auto"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::TenHalf),
            "10half"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::TenFull),
            "10full"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::HundredHalf),
            "100half"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::HundredFull),
            "100full"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::ThousandFull),
            "1000full"
        );
        assert_eq!(
            switch.convert_speed_to_fortiswitch(&SpeedDuplex::TenGFull),
            "10000full"
        );
    }

    // ========== Trap Type Conversion Tests ==========

    #[test]
    fn test_convert_trap_type_to_fortiswitch() {
        let switch = create_test_switch();
        assert_eq!(
            switch.convert_trap_type_to_fortiswitch(&TrapType::MacNotify),
            "mac-notify"
        );
        assert_eq!(
            switch.convert_trap_type_to_fortiswitch(&TrapType::LinkChange),
            "link-up-down"
        );
        assert_eq!(
            switch.convert_trap_type_to_fortiswitch(&TrapType::All),
            "all"
        );
    }

    // ========== VLAN Command Generation Tests ==========

    #[test]
    fn test_generate_vlan_commands_no_ip() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 1,
            name: "default".to_string(),
            description: None,
            ip_config: VlanIpConfig::None,
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        // Should only have Layer 2 VLAN creation (no SVI)
        assert_eq!(commands.len(), 4);
        assert_eq!(commands[0], "config switch vlan");
        assert_eq!(commands[1], "edit 1");
        assert_eq!(commands[2], "next");
        assert_eq!(commands[3], "end");
    }

    #[test]
    fn test_generate_vlan_commands_with_dhcp() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 10,
            name: "management".to_string(),
            description: Some("Management VLAN".to_string()),
            ip_config: VlanIpConfig::Dhcp,
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        // Should have Layer 2 VLAN + Layer 3 SVI with DHCP
        assert!(commands.contains(&"config switch vlan".to_string()));
        assert!(commands.contains(&"edit 10".to_string()));
        assert!(commands.contains(&"config system interface".to_string()));
        assert!(commands.contains(&"edit vlan10".to_string()));
        assert!(commands.contains(&"set vlanid 10".to_string()));
        assert!(commands.contains(&"set description \"Management VLAN\"".to_string()));
        assert!(commands.contains(&"set type vlan".to_string()));
        assert!(commands.contains(&"set interface internal".to_string()));
        assert!(commands.contains(&"set mode dhcp".to_string()));
        assert!(commands.contains(&"set allowaccess ping".to_string()));
    }

    #[test]
    fn test_generate_vlan_commands_with_static_ip() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 20,
            name: "users".to_string(),
            description: None,
            ip_config: VlanIpConfig::Static {
                address: "10.0.20.1".to_string(),
                netmask: "255.255.255.0".to_string(),
            },
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        // Should have Layer 2 VLAN + Layer 3 SVI with static IP
        assert!(commands.contains(&"config switch vlan".to_string()));
        assert!(commands.contains(&"edit 20".to_string()));
        assert!(commands.contains(&"config system interface".to_string()));
        assert!(commands.contains(&"edit vlan20".to_string()));
        assert!(commands.contains(&"set vlanid 20".to_string()));
        assert!(commands.contains(&"set type vlan".to_string()));
        assert!(commands.contains(&"set interface internal".to_string()));
        assert!(commands.contains(&"set ip 10.0.20.1 255.255.255.0".to_string()));
        assert!(commands.contains(&"set allowaccess ping".to_string()));
    }

    #[test]
    fn test_generate_vlan_commands_multiple_vlans() {
        let switch = create_test_switch();
        let vlans = vec![
            Vlan {
                id: 1,
                name: "default".to_string(),
                description: None,
                ip_config: VlanIpConfig::None,
            },
            Vlan {
                id: 10,
                name: "management".to_string(),
                description: Some("Mgmt".to_string()),
                ip_config: VlanIpConfig::Dhcp,
            },
            Vlan {
                id: 20,
                name: "users".to_string(),
                description: None,
                ip_config: VlanIpConfig::Static {
                    address: "10.0.20.1".to_string(),
                    netmask: "255.255.255.0".to_string(),
                },
            },
        ];

        let commands = switch.generate_vlan_commands(&vlans);

        // Verify Layer 2 VLANs created for all
        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"edit 10".to_string()));
        assert!(commands.contains(&"edit 20".to_string()));

        // Verify SVIs created only for VLANs with IP config
        assert!(commands.contains(&"edit vlan10".to_string()));
        assert!(commands.contains(&"edit vlan20".to_string()));
        assert!(!commands.contains(&"edit vlan1".to_string())); // No SVI for VLAN 1 (no IP)
    }

    // ========== Port Command Generation Tests ==========

    #[test]
    fn test_generate_port_commands_access_mode() {
        let switch = create_test_switch();
        let ports = vec![Port {
            port_id: "1".to_string(),
            mode: PortMode::Access,
            vlan: 10,
            tagged_vlans: vec![],
            description: Some("Test Port".to_string()),
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let commands = switch.generate_port_commands(&ports);

        // Phase 1: Switch interface (VLAN config)
        assert!(commands.contains(&"config switch interface".to_string()));
        assert!(commands.contains(&"edit port1".to_string()));
        assert!(commands.contains(&"set description \"Test Port\"".to_string()));
        assert!(commands.contains(&"set native-vlan 10".to_string()));
        assert!(commands.contains(&"set allowed-vlans 10".to_string()));
        assert!(commands.contains(&"set untagged-vlans 10".to_string()));

        // Phase 2: Physical port (status, PoE, speed)
        assert!(commands.contains(&"config switch physical-port".to_string()));
        assert!(commands.contains(&"set status up".to_string()));
        assert!(commands.contains(&"set poe-status disable".to_string()));
        assert!(commands.contains(&"set speed auto".to_string()));
    }

    #[test]
    fn test_generate_port_commands_trunk_mode() {
        let switch = create_test_switch();
        let ports = vec![Port {
            port_id: "24".to_string(),
            mode: PortMode::Trunk,
            vlan: 1,
            tagged_vlans: vec![1, 10, 20, 30],
            description: Some("Uplink".to_string()),
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: SpeedDuplex::ThousandFull,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let commands = switch.generate_port_commands(&ports);

        // Phase 1: Switch interface (VLAN config)
        assert!(commands.contains(&"config switch interface".to_string()));
        assert!(commands.contains(&"edit port24".to_string()));
        assert!(commands.contains(&"set description \"Uplink\"".to_string()));
        assert!(commands.contains(&"set native-vlan 1".to_string()));
        assert!(commands.contains(&"set allowed-vlans 1 10 20 30".to_string()));
        assert!(commands.contains(&"set untagged-vlans 1".to_string()));

        // Phase 2: Physical port
        assert!(commands.contains(&"config switch physical-port".to_string()));
        assert!(commands.contains(&"set status up".to_string()));
        assert!(commands.contains(&"set poe-status disable".to_string()));
        assert!(commands.contains(&"set speed 1000full".to_string()));
    }

    #[test]
    fn test_generate_port_commands_disabled_port() {
        let switch = create_test_switch();
        let ports = vec![Port {
            port_id: "8".to_string(),
            mode: PortMode::Access,
            vlan: 1,
            tagged_vlans: vec![],
            description: Some("Disabled Port".to_string()),
            enabled: false,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let commands = switch.generate_port_commands(&ports);

        assert!(commands.contains(&"set status down".to_string()));
    }

    #[test]
    fn test_generate_port_commands_poe_enabled() {
        let switch = create_test_switch();
        let ports = vec![Port {
            port_id: "2".to_string(),
            mode: PortMode::Access,
            vlan: 20,
            tagged_vlans: vec![],
            description: Some("PoE Port".to_string()),
            enabled: true,
            poe_enabled: true,
            mac_notify: false,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let commands = switch.generate_port_commands(&ports);

        assert!(commands.contains(&"set poe-status enable".to_string()));
    }

    #[test]
    fn test_generate_port_commands_speed_variants() {
        let switch = create_test_switch();
        let ports = vec![
            Port {
                port_id: "1".to_string(),
                mode: PortMode::Access,
                vlan: 1,
                tagged_vlans: vec![],
                description: None,
                enabled: true,
                poe_enabled: false,
                mac_notify: false,
                speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
            Port {
                port_id: "2".to_string(),
                mode: PortMode::Access,
                vlan: 1,
                tagged_vlans: vec![],
                description: None,
                enabled: true,
                poe_enabled: false,
                mac_notify: false,
                speed_duplex: SpeedDuplex::HundredFull,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
            Port {
                port_id: "3".to_string(),
                mode: PortMode::Access,
                vlan: 1,
                tagged_vlans: vec![],
                description: None,
                enabled: true,
                poe_enabled: false,
                mac_notify: false,
                speed_duplex: SpeedDuplex::ThousandFull,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
        ];

        let commands = switch.generate_port_commands(&ports);

        // Verify all three speed settings appear
        assert!(commands.contains(&"set speed auto".to_string()));
        assert!(commands.contains(&"set speed 100full".to_string()));
        assert!(commands.contains(&"set speed 1000full".to_string()));
    }

    // ========== Port Mirror Command Generation Tests ==========

    #[test]
    fn test_generate_mirror_commands_rx_direction() {
        let switch = create_test_switch();
        let mirrors = vec![PortMirror {
            session_id: "1".to_string(),
            source_ports: vec!["1".to_string(), "2".to_string()],
            destination_port: "10".to_string(),
            direction: MirrorDirection::Rx,
        }];

        let commands = switch.generate_mirror_commands(&mirrors);

        assert_eq!(commands[0], "config switch mirror");
        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"set status active".to_string()));
        assert!(commands.contains(&"set dst port10".to_string()));
        assert!(commands.contains(&"set src-ingress port1 port2".to_string()));
        assert!(!commands.iter().any(|c| c.contains("src-egress")));
        assert_eq!(commands.last().unwrap(), "end");
    }

    #[test]
    fn test_generate_mirror_commands_tx_direction() {
        let switch = create_test_switch();
        let mirrors = vec![PortMirror {
            session_id: "1".to_string(),
            source_ports: vec!["1".to_string()],
            destination_port: "10".to_string(),
            direction: MirrorDirection::Tx,
        }];

        let commands = switch.generate_mirror_commands(&mirrors);

        assert!(commands.contains(&"set src-egress port1".to_string()));
        assert!(!commands.iter().any(|c| c.contains("src-ingress")));
    }

    #[test]
    fn test_generate_mirror_commands_both_direction() {
        let switch = create_test_switch();
        let mirrors = vec![PortMirror {
            session_id: "1".to_string(),
            source_ports: vec!["1".to_string()],
            destination_port: "10".to_string(),
            direction: MirrorDirection::Both,
        }];

        let commands = switch.generate_mirror_commands(&mirrors);

        // Both directions should be configured
        assert!(commands.contains(&"set src-ingress port1".to_string()));
        assert!(commands.contains(&"set src-egress port1".to_string()));
    }

    #[test]
    fn test_generate_mirror_commands_multiple_sessions() {
        let switch = create_test_switch();
        let mirrors = vec![
            PortMirror {
                session_id: "1".to_string(),
                source_ports: vec!["1".to_string()],
                destination_port: "10".to_string(),
                direction: MirrorDirection::Both,
            },
            PortMirror {
                session_id: "2".to_string(),
                source_ports: vec!["5".to_string(), "6".to_string()],
                destination_port: "11".to_string(),
                direction: MirrorDirection::Rx,
            },
        ];

        let commands = switch.generate_mirror_commands(&mirrors);

        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"edit 2".to_string()));
        assert!(commands.contains(&"set dst port10".to_string()));
        assert!(commands.contains(&"set dst port11".to_string()));
    }

    // ========== SNMP Command Generation Tests ==========

    #[test]
    fn test_generate_snmp_commands_single_community_no_traps() {
        let switch = create_test_switch();
        let snmp_config = SnmpConfig {
            communities: vec![SnmpCommunity::new("public".to_string(), SnmpAccess::Operator)],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        };

        let commands = switch.generate_snmp_commands(&snmp_config);

        assert_eq!(commands[0], "config system snmp community");
        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"set name \"public\"".to_string()));
        assert!(commands.contains(&"set status enable".to_string()));
        assert!(commands.contains(&"set query-v1-status enable".to_string()));
        assert!(commands.contains(&"set query-v2c-status enable".to_string()));
        assert_eq!(commands.last().unwrap(), "end");
    }

    #[test]
    fn test_generate_snmp_commands_with_trap_receiver() {
        let switch = create_test_switch();
        let snmp_config = SnmpConfig {
            communities: vec![SnmpCommunity::new("public".to_string(), SnmpAccess::Operator)],
            trap_receivers: vec![SnmpTrapReceiver {
                host: "192.168.1.200".to_string(),
                community: "public".to_string(),
                version: Some("2c".to_string()),
            }],
            enabled_traps: vec![TrapType::MacNotify, TrapType::LinkChange], reads: None,
        };

        let commands = switch.generate_snmp_commands(&snmp_config);

        // Verify trap receiver configuration
        assert!(commands.contains(&"set trap-v1-status enable".to_string()));
        assert!(commands.contains(&"set trap-v2c-status enable".to_string()));
        assert!(commands.contains(&"set events mac-notify link-up-down".to_string()));
        assert!(commands.contains(&"config hosts".to_string()));
        assert!(commands.contains(&"set ip 192.168.1.200".to_string()));
        assert!(commands.contains(&"set interface internal".to_string()));
    }

    #[test]
    fn test_generate_snmp_commands_multiple_communities() {
        let switch = create_test_switch();
        let snmp_config = SnmpConfig {
            communities: vec![
                SnmpCommunity::new("public".to_string(), SnmpAccess::Operator),
                SnmpCommunity::new("private".to_string(), SnmpAccess::Unrestricted),
            ],
            trap_receivers: vec![SnmpTrapReceiver {
                host: "192.168.1.200".to_string(),
                community: "public".to_string(),
                version: Some("2c".to_string()),
            }],
            enabled_traps: vec![], reads: None,
        };

        let commands = switch.generate_snmp_commands(&snmp_config);

        // First community gets trap receivers
        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"set name \"public\"".to_string()));
        assert!(commands.contains(&"config hosts".to_string()));

        // Second community without trap receivers
        assert!(commands.contains(&"edit 2".to_string()));
        assert!(commands.contains(&"set name \"private\"".to_string()));
    }

    #[test]
    fn test_generate_snmp_commands_multiple_trap_receivers() {
        let switch = create_test_switch();
        let snmp_config = SnmpConfig {
            communities: vec![SnmpCommunity::new("public".to_string(), SnmpAccess::Operator)],
            trap_receivers: vec![
                SnmpTrapReceiver {
                    host: "192.168.1.200".to_string(),
                    community: "public".to_string(),
                    version: Some("2c".to_string()),
                },
                SnmpTrapReceiver {
                    host: "192.168.1.201".to_string(),
                    community: "public".to_string(),
                    version: Some("2c".to_string()),
                },
            ],
            enabled_traps: vec![], reads: None,
        };

        let commands = switch.generate_snmp_commands(&snmp_config);

        // Verify both receivers are configured
        assert!(commands.contains(&"config hosts".to_string()));
        assert!(commands.contains(&"set ip 192.168.1.200".to_string()));
        assert!(commands.contains(&"set ip 192.168.1.201".to_string()));
    }

    #[test]
    fn test_generate_snmp_commands_all_trap_types() {
        let switch = create_test_switch();
        let snmp_config = SnmpConfig {
            communities: vec![SnmpCommunity::new("public".to_string(), SnmpAccess::Operator)],
            trap_receivers: vec![SnmpTrapReceiver {
                host: "192.168.1.200".to_string(),
                community: "public".to_string(),
                version: Some("2c".to_string()),
            }],
            enabled_traps: vec![TrapType::MacNotify, TrapType::LinkChange, TrapType::All], reads: None,
        };

        let commands = switch.generate_snmp_commands(&snmp_config);

        // Verify all trap types are converted correctly
        assert!(commands.contains(&"set events mac-notify link-up-down all".to_string()));
    }

    // ========== Remove Commands Tests ==========

    #[test]
    fn test_generate_remove_vlan_commands() {
        let switch = create_test_switch();
        let vlan_ids = vec![10, 20, 30];

        let commands = switch.generate_remove_vlan_commands(&vlan_ids);

        assert_eq!(commands[0], "config switch vlan");
        assert!(commands.contains(&"delete 10".to_string()));
        assert!(commands.contains(&"delete 20".to_string()));
        assert!(commands.contains(&"delete 30".to_string()));
        assert_eq!(commands.last().unwrap(), "end");
    }

    #[test]
    fn test_generate_remove_mirror_commands() {
        let switch = create_test_switch();
        let session_ids = vec!["1".to_string(), "2".to_string()];

        let commands = switch.generate_remove_mirror_commands(&session_ids);

        assert_eq!(commands[0], "config switch mirror");
        assert!(commands.contains(&"delete 1".to_string()));
        assert!(commands.contains(&"delete 2".to_string()));
        assert_eq!(commands.last().unwrap(), "end");
    }

    // ========== Validation Tests ==========

    #[test]
    fn test_validate_configuration_valid() {
        let mut config = create_test_config();
        config.vlans = vec![Vlan {
            id: 10,
            name: "management".to_string(),
            description: None,
            ip_config: VlanIpConfig::None,
        }];
        config.ports = vec![Port {
            port_id: "1".to_string(),
            mode: PortMode::Access,
            vlan: 10,
            tagged_vlans: vec![],
            description: None,
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);
        assert!(switch.validate_configuration().is_ok());
    }

    #[test]
    fn test_validate_configuration_invalid_vlan_id() {
        let mut config = create_test_config();
        config.vlans = vec![Vlan {
            id: 5000, // Invalid: > 4094
            name: "invalid".to_string(),
            description: None,
            ip_config: VlanIpConfig::None,
        }];

        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);
        let result = switch.validate_configuration();

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), VendorError::ValidationError(_)));
    }

    #[test]
    fn test_validate_configuration_invalid_port_vlan() {
        let mut config = create_test_config();
        config.ports = vec![Port {
            port_id: "1".to_string(),
            mode: PortMode::Access,
            vlan: 9999, // Invalid: > 4094
            tagged_vlans: vec![],
            description: None,
            enabled: true,
            poe_enabled: false,
            mac_notify: false,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);
        let result = switch.validate_configuration();

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), VendorError::ValidationError(_)));
    }

    // ========== Integration Tests - Full Command Flow ==========

    #[test]
    fn test_full_vlan_port_mirror_snmp_commands() {
        let mut config = create_test_config();
        config.vlans = vec![
            Vlan {
                id: 1,
                name: "default".to_string(),
                description: None,
                ip_config: VlanIpConfig::None,
            },
            Vlan {
                id: 10,
                name: "management".to_string(),
                description: Some("Management VLAN".to_string()),
                ip_config: VlanIpConfig::Dhcp,
            },
        ];
        config.ports = vec![
            Port {
                port_id: "1".to_string(),
                mode: PortMode::Access,
                vlan: 10,
                tagged_vlans: vec![],
                description: Some("Management Port".to_string()),
                enabled: true,
                poe_enabled: false,
                mac_notify: false,
                speed_duplex: SpeedDuplex::Auto,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
            Port {
                port_id: "24".to_string(),
                mode: PortMode::Trunk,
                vlan: 1,
                tagged_vlans: vec![1, 10],
                description: Some("Uplink".to_string()),
                enabled: true,
                poe_enabled: false,
                mac_notify: false,
                speed_duplex: SpeedDuplex::ThousandFull,
                vlan_name: None,
                tagged_vlan_refs: vec![],
            },
        ];
        config.port_mirrors = vec![PortMirror {
            session_id: "1".to_string(),
            source_ports: vec!["1".to_string()],
            destination_port: "10".to_string(),
            direction: MirrorDirection::Both,
        }];
        config.snmp = Some(SnmpConfig {
            communities: vec![SnmpCommunity::new("public".to_string(), SnmpAccess::Operator)],
            trap_receivers: vec![SnmpTrapReceiver {
                host: "192.168.1.200".to_string(),
                community: "public".to_string(),
                version: Some("2c".to_string()),
            }],
            enabled_traps: vec![TrapType::MacNotify, TrapType::LinkChange], reads: None,
        });

        let switch = FortiswitchSwitch::new(config.clone(), RuntimeConfig::default(), false);

        // Test VLAN commands
        let vlan_commands = switch.generate_vlan_commands(&config.vlans);
        assert!(vlan_commands.contains(&"config switch vlan".to_string()));
        assert!(vlan_commands.contains(&"edit 1".to_string()));
        assert!(vlan_commands.contains(&"edit 10".to_string()));
        assert!(vlan_commands.contains(&"config system interface".to_string()));
        assert!(vlan_commands.contains(&"edit vlan10".to_string()));

        // Test port commands
        let port_commands = switch.generate_port_commands(&config.ports);
        assert!(port_commands.contains(&"config switch interface".to_string()));
        assert!(port_commands.contains(&"edit port1".to_string()));
        assert!(port_commands.contains(&"edit port24".to_string()));
        assert!(port_commands.contains(&"config switch physical-port".to_string()));

        // Test mirror commands
        let mirror_commands = switch.generate_mirror_commands(&config.port_mirrors);
        assert!(mirror_commands.contains(&"config switch mirror".to_string()));
        assert!(mirror_commands.contains(&"edit 1".to_string()));

        // Test SNMP commands
        let snmp_commands = switch.generate_snmp_commands(config.snmp.as_ref().unwrap());
        assert!(snmp_commands.contains(&"config system snmp community".to_string()));
        assert!(snmp_commands.contains(&"set events mac-notify link-up-down".to_string()));
    }

    #[test]
    fn test_management_vlan_diff_add() {
        use crate::diff::compute_diff;

        let mut config = create_test_config();

        // Current state: no management VLAN
        let current_state = SwitchState {
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            management_vlan: None,
            hostname: None,
            warnings: vec![],
        };

        // Desired config: add management VLAN 77
        config.management_vlan = Some(77);
        config.vlans.push(Vlan {
            id: 77,
            name: "mgmt".to_string(),
            description: Some("Management VLAN".to_string()),
            ip_config: VlanIpConfig::Static {
                address: "192.168.77.1".to_string(),
                netmask: "255.255.255.0".to_string(),
            },
        });

        let diff = compute_diff(&current_state, &config, false);

        assert!(diff.management_vlan_changed, "Should detect management VLAN being added");
        assert_eq!(diff.management_vlan, Some(77), "Should show new management VLAN");
    }

    #[test]
    fn test_management_vlan_diff_change() {
        use crate::diff::compute_diff;

        let mut config = create_test_config();

        // Current state: management VLAN 10
        let current_state = SwitchState {
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            management_vlan: Some(10),
            hostname: None,
            warnings: vec![],
        };

        // Desired config: change to management VLAN 88
        config.management_vlan = Some(88);
        config.vlans.push(Vlan {
            id: 88,
            name: "management".to_string(),
            description: None,
            ip_config: VlanIpConfig::Dhcp,
        });

        let diff = compute_diff(&current_state, &config, false);

        assert!(diff.management_vlan_changed, "Should detect management VLAN change");
        assert_eq!(diff.management_vlan, Some(88), "Should show new management VLAN");
    }

    #[test]
    fn test_management_vlan_diff_remove() {
        use crate::diff::compute_diff;

        let config = create_test_config();

        // Current state: management VLAN 60
        let current_state = SwitchState {
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            management_vlan: Some(60),
            hostname: None,
            warnings: vec![],
        };

        // Desired config: remove management VLAN (defaults to None)
        let diff = compute_diff(&current_state, &config, false);

        assert!(diff.management_vlan_changed, "Should detect management VLAN being removed");
        assert_eq!(diff.management_vlan, None, "Should show no management VLAN");
    }

    #[test]
    fn test_management_vlan_diff_no_change() {
        use crate::diff::compute_diff;

        let mut config = create_test_config();

        // Current state: management VLAN 25
        let current_state = SwitchState {
            vlans: vec![],
            ports: vec![],
            port_mirrors: vec![],
            snmp: None,
            management_vlan: Some(25),
            hostname: None,
            warnings: vec![],
        };

        // Desired config: same management VLAN 25
        config.management_vlan = Some(25);

        let diff = compute_diff(&current_state, &config, false);

        assert!(!diff.management_vlan_changed, "Should not detect change when management VLAN is same");
    }

    #[test]
    fn test_parse_management_vlan_static_ip() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit vlan77",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh snmp",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should parse VLAN interface with static IP as management VLAN");
    }

    #[test]
    fn test_parse_management_vlan_quoted_format() {
        let switch = create_test_switch();

        // FortiSwitch uses quoted interface names in show full-configuration
        let running_config = vec![
            "config system interface",
            "    edit \"vlan77\"",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh snmp",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should parse VLAN interface with quoted name");
    }

    #[test]
    fn test_parse_management_vlan_dhcp() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit vlan88",
            "        set mode dhcp",
            "        set allowaccess ping https ssh",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(88), "Should parse VLAN interface with DHCP as management VLAN");
    }

    #[test]
    fn test_parse_management_vlan_multiple_vlans() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit vlan10",
            "        set description \"Data VLAN\"",
            "    next",
            "    edit vlan77",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh snmp",
            "    next",
            "    edit vlan99",
            "        set ip 192.168.99.1 255.255.255.0",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should return first VLAN with IP and allowaccess");
    }

    #[test]
    fn test_parse_management_vlan_no_allowaccess() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit vlan77",
            "        set ip 192.168.77.1 255.255.255.0",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        // Parser requires BOTH IP and management-level allowaccess (SSH/HTTPS)
        // A VLAN with only IP but no SSH/HTTPS access is not a management VLAN
        assert_eq!(result, None, "Should return None when VLAN has IP but no SSH/HTTPS allowaccess");
    }

    #[test]
    fn test_parse_management_vlan_with_nested_config() {
        let switch = create_test_switch();

        // Test parsing when there are nested config blocks (like config secondaryip)
        let running_config = vec![
            "config system interface",
            "    edit \"internal\"",
            "        set mode dhcp",
            "        config secondaryip",  // Nested config block
            "            edit 1",
            "                set ip 192.168.1.99 255.255.255.0",
            "            next",
            "        end",  // This should NOT exit the system interface block
            "    next",
            "    edit \"vlan77\"",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh snmp",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should correctly parse management VLAN even with nested config blocks");
    }

    #[test]
    fn test_parse_management_vlan_only_ping_allowaccess() {
        let switch = create_test_switch();

        // VLAN with IP but only ping allowaccess should NOT be detected as management VLAN
        let running_config = vec![
            "config system interface",
            "    edit \"vlan10\"",
            "        set ip 10.0.10.1 255.255.255.0",
            "        set allowaccess ping",  // Only ping, no SSH/HTTPS
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, None, "Should return None for VLAN with only ping allowaccess");
    }

    #[test]
    fn test_parse_management_vlan_https_only() {
        let switch = create_test_switch();

        // VLAN with HTTPS allowaccess should be detected as management VLAN
        let running_config = vec![
            "config system interface",
            "    edit \"vlan99\"",
            "        set ip 192.168.99.1 255.255.255.0",
            "        set allowaccess ping https",  // Has HTTPS
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(99), "Should detect VLAN with HTTPS allowaccess as management VLAN");
    }

    #[test]
    fn test_parse_management_vlan_ssh_only() {
        let switch = create_test_switch();

        // VLAN with SSH allowaccess should be detected as management VLAN
        let running_config = vec![
            "config system interface",
            "    edit \"vlan100\"",
            "        set ip 10.0.100.1 255.255.255.0",
            "        set allowaccess ssh ping",  // Has SSH
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(100), "Should detect VLAN with SSH allowaccess as management VLAN");
    }

    #[test]
    fn test_parse_management_vlan_multiple_ping_only_vlans() {
        let switch = create_test_switch();

        // Multiple VLANs with IP + ping but no management access, then one with SSH
        let running_config = vec![
            "config system interface",
            "    edit \"vlan10\"",
            "        set ip 10.0.10.1 255.255.255.0",
            "        set allowaccess ping",
            "    next",
            "    edit \"vlan20\"",
            "        set ip 10.0.20.1 255.255.255.0",
            "        set allowaccess ping",
            "    next",
            "    edit \"vlan77\"",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh",  // First one with SSH/HTTPS
            "    next",
            "    edit \"vlan30\"",
            "        set ip 10.0.30.1 255.255.255.0",
            "        set allowaccess ping",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should return first VLAN with SSH/HTTPS, ignoring ping-only VLANs");
    }

    #[test]
    fn test_parse_management_vlan_deeply_nested_config() {
        let switch = create_test_switch();

        // Test with multiple levels of nested config blocks
        let running_config = vec![
            "config system interface",
            "    edit \"internal\"",
            "        set mode dhcp",
            "        config secondaryip",  // Nested level 1
            "            edit 1",
            "                set ip 192.168.1.99 255.255.255.0",
            "                config some-nested-block",  // Nested level 2
            "                    edit 1",
            "                        set something value",
            "                    next",
            "                end",  // Exit level 2
            "            next",
            "        end",  // Exit level 1
            "    next",
            "    edit \"vlan77\"",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess https",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should handle deeply nested config blocks correctly");
    }

    #[test]
    fn test_parse_management_vlan_no_ip() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit vlan77",
            "        set allowaccess ping https ssh snmp",
            "    next",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, None, "Should return None when VLAN has allowaccess but no IP");
    }

    #[test]
    fn test_parse_management_vlan_none() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system global",
            "    set hostname \"fortiswitch-01\"",
            "end",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, None, "Should return None when no VLAN interfaces exist");
    }

    #[test]
    fn test_parse_management_vlan_at_end() {
        let switch = create_test_switch();

        let running_config = vec![
            "config system interface",
            "    edit port1",
            "        set mode static",
            "    next",
            "    edit vlan77",
            "        set ip 192.168.77.1 255.255.255.0",
            "        set allowaccess ping https ssh snmp",
        ];

        let result = switch.parse_management_vlan(&running_config);
        assert_eq!(result, Some(77), "Should parse VLAN at end of config");
    }

    // ========== VLAN Boundary ID Tests ==========

    #[test]
    fn test_generate_vlan_commands_boundary_id_1() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 1,
            name: "default".to_string(),
            description: None,
            ip_config: VlanIpConfig::None,
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        assert!(commands.contains(&"config switch vlan".to_string()));
        assert!(commands.contains(&"edit 1".to_string()));
        assert!(commands.contains(&"next".to_string()));
        assert!(commands.contains(&"end".to_string()));
        // No SVI should be created for VlanIpConfig::None
        assert!(!commands.contains(&"edit vlan1".to_string()));
    }

    #[test]
    fn test_generate_vlan_commands_boundary_id_4094() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 4094,
            name: "max-vlan".to_string(),
            description: Some("Maximum VLAN ID".to_string()),
            ip_config: VlanIpConfig::Static {
                address: "10.40.94.1".to_string(),
                netmask: "255.255.255.0".to_string(),
            },
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        // Layer 2 VLAN creation
        assert!(commands.contains(&"config switch vlan".to_string()));
        assert!(commands.contains(&"edit 4094".to_string()));

        // Layer 3 SVI creation
        assert!(commands.contains(&"config system interface".to_string()));
        assert!(commands.contains(&"edit vlan4094".to_string()));
        assert!(commands.contains(&"set vlanid 4094".to_string()));
        assert!(commands.contains(&"set description \"Maximum VLAN ID\"".to_string()));
        assert!(commands.contains(&"set ip 10.40.94.1 255.255.255.0".to_string()));
        assert!(commands.contains(&"set allowaccess ping".to_string()));
    }

    // ========== VLAN Name with Special Characters ==========

    #[test]
    fn test_generate_vlan_commands_name_with_backtick() {
        let switch = create_test_switch();
        let vlans = vec![Vlan {
            id: 50,
            name: "test`vlan".to_string(),
            description: Some("VLAN with `backtick` in desc".to_string()),
            ip_config: VlanIpConfig::Dhcp,
        }];

        let commands = switch.generate_vlan_commands(&vlans);

        // Layer 2 VLAN creation (no name is set here for FortiSwitch)
        assert!(commands.contains(&"config switch vlan".to_string()));
        assert!(commands.contains(&"edit 50".to_string()));

        // Layer 3 SVI - description should be passed through as-is
        assert!(commands.contains(&"config system interface".to_string()));
        assert!(commands.contains(&"edit vlan50".to_string()));
        assert!(commands.contains(&"set description \"VLAN with `backtick` in desc\"".to_string()));
        assert!(commands.contains(&"set mode dhcp".to_string()));
    }

    // ========== mac_notify Handling ==========

    #[test]
    fn test_generate_port_commands_mac_notify_not_supported() {
        let switch = create_test_switch();
        let ports = vec![Port {
            port_id: "5".to_string(),
            mode: PortMode::Access,
            vlan: 10,
            tagged_vlans: vec![],
            description: Some("Test Port".to_string()),
            enabled: true,
            poe_enabled: false,
            mac_notify: true,
            speed_duplex: SpeedDuplex::Auto,
            vlan_name: None,
            tagged_vlan_refs: vec![],
        }];

        let commands = switch.generate_port_commands(&ports);

        // FortiSwitch does not support per-port mac_notify, so no
        // mac-notification commands should appear anywhere in the output.
        // Skip description commands since they are user-provided strings.
        for cmd in &commands {
            if cmd.starts_with("set description") {
                continue;
            }
            assert!(
                !cmd.to_lowercase().contains("mac-notif"),
                "FortiSwitch should not generate mac-notification commands, but found: {}",
                cmd
            );
            assert!(
                !cmd.to_lowercase().contains("mac_notif"),
                "FortiSwitch should not generate mac_notify commands, but found: {}",
                cmd
            );
        }

        // Verify it still generates normal port commands correctly
        assert!(commands.contains(&"config switch interface".to_string()));
        assert!(commands.contains(&"edit port5".to_string()));
        assert!(commands.contains(&"set native-vlan 10".to_string()));
        assert!(commands.contains(&"config switch physical-port".to_string()));
        assert!(commands.contains(&"set status up".to_string()));
        assert!(commands.contains(&"set speed auto".to_string()));
    }

    // ========== Full State Parsing Tests ==========
    //
    // Regression coverage for the incident on IT-02876: `parse_current_state`
    // used to only ever extract `management_vlan`, so it always reported an
    // empty state — tripping the "parsed state completely empty but desired
    // config is not" safety check on every single reconcile, forever. These
    // tests exercise the parsers against hand-built FortiOS CLI output
    // matching this file's own command generators exactly (see
    // `generate_vlan_commands`/`generate_port_commands`/etc.) — the same
    // round-trip already relied on by `parse_management_vlan`.

    fn create_test_switch_with_vlans(vlans: Vec<Vlan>) -> FortiswitchSwitch {
        let mut config = create_test_config();
        config.vlans = vlans;
        FortiswitchSwitch::new(config, RuntimeConfig::default(), false)
    }

    #[test]
    fn test_parse_switch_vlan_ids_multiple() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch vlan",
            "    edit 1",
            "    next",
            "    edit 101",
            "    next",
            "    edit 102",
            "    next",
            "end",
        ];
        assert_eq!(switch.parse_switch_vlan_ids(&lines), vec![1, 101, 102]);
    }

    #[test]
    fn test_parse_switch_vlan_ids_empty_block() {
        let switch = create_test_switch();
        let lines = vec!["config switch vlan", "end"];
        assert!(switch.parse_switch_vlan_ids(&lines).is_empty());
    }

    #[test]
    fn test_parse_switch_vlan_ids_no_block() {
        let switch = create_test_switch();
        let lines = vec!["config system interface", "end"];
        assert!(switch.parse_switch_vlan_ids(&lines).is_empty());
    }

    #[test]
    fn test_parse_svi_details_static_ip_and_description() {
        let switch = create_test_switch();
        let lines = vec![
            "config system interface",
            "    edit vlan101",
            "        set vlanid 101",
            "        set description \"Setup 1\"",
            "        set ip 192.168.101.1 255.255.255.0",
            "    next",
            "end",
        ];
        let details = switch.parse_svi_details(&lines);
        let d = details.get(&101).expect("vlan101 should be present");
        assert_eq!(d.description, Some("Setup 1".to_string()));
        assert_eq!(d.ip_config, VlanIpConfig::Static {
            address: "192.168.101.1".to_string(),
            netmask: "255.255.255.0".to_string(),
        });
    }

    #[test]
    fn test_parse_svi_details_dhcp() {
        let switch = create_test_switch();
        let lines = vec![
            "config system interface",
            "    edit vlan42",
            "        set mode dhcp",
            "    next",
            "end",
        ];
        let details = switch.parse_svi_details(&lines);
        assert_eq!(details.get(&42).unwrap().ip_config, VlanIpConfig::Dhcp);
    }

    #[test]
    fn test_parse_svi_details_multiple_interfaces() {
        let switch = create_test_switch();
        let lines = vec![
            "config system interface",
            "    edit vlan42",
            "        set mode dhcp",
            "    next",
            "    edit \"vlan101\"",
            "        set ip 192.168.101.1 255.255.255.0",
            "    next",
            "end",
        ];
        let details = switch.parse_svi_details(&lines);
        assert_eq!(details.len(), 2);
        assert_eq!(details.get(&42).unwrap().ip_config, VlanIpConfig::Dhcp);
        assert!(matches!(details.get(&101).unwrap().ip_config, VlanIpConfig::Static { .. }));
    }

    #[test]
    fn test_parse_svi_details_none_when_no_interfaces() {
        let switch = create_test_switch();
        let lines = vec!["config system interface", "end"];
        assert!(switch.parse_svi_details(&lines).is_empty());
    }

    #[test]
    fn test_parse_current_state_vlans_name_from_desired_config() {
        // The device never stores a VLAN's name (see generate_vlan_commands) —
        // only its id, so the name must come from the desired config when we
        // have one for that id.
        let switch = create_test_switch_with_vlans(vec![
            Vlan { id: 101, name: "setup-1".to_string(), description: None, ip_config: VlanIpConfig::None },
        ]);
        let switch_vlan_lines = vec!["config switch vlan", "    edit 101", "    next", "end"];
        let svi_details = switch.parse_svi_details(&["config system interface", "end"]);
        let vlan_ids = switch.parse_switch_vlan_ids(&switch_vlan_lines);

        assert_eq!(vlan_ids, vec![101]);
        assert!(svi_details.is_empty(), "no SVI for a VLAN with ip_config: none");
    }

    #[test]
    fn test_parse_switch_interface_ports_access_port() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch interface",
            "    edit port1",
            "        set description \"RTX3481\"",
            "        set native-vlan 101",
            "        set allowed-vlans 101",
            "        set untagged-vlans 101",
            "    next",
            "end",
        ];
        let ports = switch.parse_switch_interface_ports(&lines);
        let p = ports.get("port1").expect("port1 should be present");
        assert_eq!(p.description, Some("RTX3481".to_string()));
        assert_eq!(p.native_vlan, Some(101));
        assert_eq!(p.allowed_vlans, vec![101]);
    }

    #[test]
    fn test_parse_switch_interface_ports_trunk_port() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch interface",
            "    edit port26",
            "        set description \"Router\"",
            "        set native-vlan 666",
            "        set allowed-vlans 42 101 102 666",
            "        set untagged-vlans 666",
            "    next",
            "end",
        ];
        let ports = switch.parse_switch_interface_ports(&lines);
        let p = ports.get("port26").unwrap();
        assert_eq!(p.native_vlan, Some(666));
        assert_eq!(p.allowed_vlans, vec![42, 101, 102, 666]);
    }

    #[test]
    fn test_parse_switch_interface_ports_multiple_ports() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch interface",
            "    edit port1",
            "        set native-vlan 101",
            "        set allowed-vlans 101",
            "    next",
            "    edit port2",
            "        set native-vlan 102",
            "        set allowed-vlans 102",
            "    next",
            "end",
        ];
        let ports = switch.parse_switch_interface_ports(&lines);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports.get("port1").unwrap().native_vlan, Some(101));
        assert_eq!(ports.get("port2").unwrap().native_vlan, Some(102));
    }

    #[test]
    fn test_parse_physical_ports_enabled_poe_speed() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch physical-port",
            "    edit port1",
            "        set status up",
            "        set poe-status enable",
            "        set speed auto",
            "    next",
            "    edit port2",
            "        set status down",
            "        set poe-status disable",
            "        set speed 1000full",
            "    next",
            "end",
        ];
        let ports = switch.parse_physical_ports(&lines);
        let p1 = ports.get("port1").unwrap();
        assert_eq!(p1.enabled, Some(true));
        assert_eq!(p1.poe_enabled, Some(true));
        assert_eq!(p1.speed_duplex, Some(SpeedDuplex::Auto));

        let p2 = ports.get("port2").unwrap();
        assert_eq!(p2.enabled, Some(false));
        assert_eq!(p2.poe_enabled, Some(false));
        assert_eq!(p2.speed_duplex, Some(SpeedDuplex::ThousandFull));
    }

    #[test]
    fn test_parse_physical_ports_absent_lines_stay_none() {
        // Real hardware (FortiSwitch 124F-FPOE): show switch physical-port
        // never prints set status/set poe-status when they're already at
        // this switch's own default — only lldp-profile and speed appeared.
        let switch = create_test_switch();
        let lines = vec![
            "config switch physical-port",
            "    edit \"port1\"",
            "        set lldp-profile \"default-auto-isl\"",
            "        set speed auto",
            "    next",
            "end",
        ];
        let ports = switch.parse_physical_ports(&lines);
        let p1 = ports.get("port1").unwrap();
        assert_eq!(p1.enabled, None, "status line never appeared, must not be assumed");
        assert_eq!(p1.poe_enabled, None, "poe-status line never appeared, must not be assumed");
        assert_eq!(p1.speed_duplex, Some(SpeedDuplex::Auto));
    }

    #[test]
    fn test_parse_vlan_list_comma_separated_with_ranges() {
        // Real hardware (FortiSwitch 124F-FPOE): `show switch interface`
        // compressed a trunk's allowed-vlans into exactly this form.
        assert_eq!(
            FortiswitchSwitch::parse_vlan_list("42,101-104,501"),
            vec![42, 101, 102, 103, 104, 501]
        );
    }

    #[test]
    fn test_parse_vlan_list_space_separated_no_ranges() {
        // The write side (generate_port_commands) uses this form.
        assert_eq!(FortiswitchSwitch::parse_vlan_list("42 101 102"), vec![42, 101, 102]);
    }

    #[test]
    fn test_parse_vlan_list_single_value() {
        assert_eq!(FortiswitchSwitch::parse_vlan_list("101"), vec![101]);
    }

    #[test]
    fn test_parse_switch_interface_ports_trunk_with_range_notation() {
        // Regression: the original bug found on real hardware — a
        // whitespace-only split against "42,101-104,501" (no spaces at all)
        // parsed as a single invalid token and silently dropped everything.
        let switch = create_test_switch();
        let lines = vec![
            "config switch interface",
            "    edit \"port26\"",
            "        set native-vlan 666",
            "        set allowed-vlans 42,101-104,666",
            "    next",
            "end",
        ];
        let ports = switch.parse_switch_interface_ports(&lines);
        let p = ports.get("port26").unwrap();
        assert_eq!(p.allowed_vlans, vec![42, 101, 102, 103, 104, 666]);
    }

    #[test]
    fn test_build_ports_poe_capable_port_defaults_to_enabled_when_unmentioned() {
        // Regression: PhysicalPortInfo::poe_enabled being None (the
        // set poe-status line never appeared) used to fall back to a flat
        // `false`, permanently misreporting every already-correct PoE port
        // as needing reconfiguration. Port "1" on Fortiswitch124F_FPOE is a
        // PoE-capable copper port (see models.rs port_capabilities), so the
        // fallback must be `true`, not `false`.
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port1".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(101),
            allowed_vlans: vec![101],
        });
        let mut physical = std::collections::HashMap::new();
        physical.insert("port1".to_string(), PhysicalPortInfo {
            enabled: None,
            poe_enabled: None,
            speed_duplex: None,
        });

        let ports = switch.build_ports(interfaces, physical);
        let p = &ports[0];
        assert!(p.enabled, "absent status line should default to up");
        assert!(p.poe_enabled, "absent poe-status on a PoE-capable port should default to enabled");
        assert_eq!(p.speed_duplex, SpeedDuplex::Auto);
    }

    #[test]
    fn test_is_numbered_port() {
        assert!(FortiswitchSwitch::is_numbered_port("port1"));
        assert!(FortiswitchSwitch::is_numbered_port("port24"));
        assert!(!FortiswitchSwitch::is_numbered_port("internal"));
        assert!(!FortiswitchSwitch::is_numbered_port("port"));
        assert!(!FortiswitchSwitch::is_numbered_port("portA"));
    }

    #[test]
    fn test_build_ports_excludes_internal_interface() {
        // Regression: real hardware's `show switch interface` lists
        // FortiSwitch's own "internal" CPU/management interface alongside
        // the real numbered ports. Treating it as a stray configurable port
        // made the diff engine want to "reset" it every reconcile cycle
        // (enforce_port_config was on) even though it was never a real port.
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port1".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(101),
            allowed_vlans: vec![101],
        });
        interfaces.insert("internal".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(42),
            allowed_vlans: vec![42],
        });

        let ports = switch.build_ports(interfaces, std::collections::HashMap::new());
        assert_eq!(ports.len(), 1, "the 'internal' interface must be excluded");
        assert_eq!(ports[0].port_id, "1");
    }

    #[test]
    fn test_build_ports_non_poe_port_defaults_to_disabled_when_unmentioned() {
        // Port "25" on Fortiswitch124F_FPOE is an SFP+ uplink — not
        // PoE-capable at all — so an absent poe-status line must default to
        // false there, unlike a copper port.
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port25".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(666),
            allowed_vlans: vec![666],
        });
        let mut physical = std::collections::HashMap::new();
        physical.insert("port25".to_string(), PhysicalPortInfo::default());

        let ports = switch.build_ports(interfaces, physical);
        assert!(!ports[0].poe_enabled);
    }

    #[test]
    fn test_build_ports_merges_interface_and_physical_access_mode() {
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port1".to_string(), PortInterfaceInfo {
            description: Some("RTX3481".to_string()),
            native_vlan: Some(101),
            allowed_vlans: vec![101],
        });
        let mut physical = std::collections::HashMap::new();
        physical.insert("port1".to_string(), PhysicalPortInfo {
            enabled: Some(true),
            poe_enabled: Some(true),
            speed_duplex: Some(SpeedDuplex::Auto),
        });

        let ports = switch.build_ports(interfaces, physical);
        assert_eq!(ports.len(), 1);
        let p = &ports[0];
        assert_eq!(p.port_id, "1");
        assert_eq!(p.vlan, 101);
        assert!(p.tagged_vlans.is_empty());
        assert_eq!(p.mode, PortMode::Access);
        assert!(p.enabled);
        assert!(p.poe_enabled);
        assert_eq!(p.description, Some("RTX3481".to_string()));
    }

    #[test]
    fn test_build_ports_trunk_mode_excludes_native_from_tagged() {
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port26".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(666),
            allowed_vlans: vec![42, 101, 102, 666],
        });
        let ports = switch.build_ports(interfaces, std::collections::HashMap::new());
        let p = &ports[0];
        assert_eq!(p.port_id, "26");
        assert_eq!(p.vlan, 666);
        assert_eq!(p.tagged_vlans, vec![42, 101, 102]);
        assert_eq!(p.mode, PortMode::Trunk);
    }

    #[test]
    fn test_build_ports_missing_physical_falls_back_to_defaults() {
        // Port "5" is a PoE-capable copper port on Fortiswitch124F_FPOE, so
        // with no physical-port data at all the model-aware fallback (see
        // build_ports) defaults poe_enabled to true, not a flat false.
        let switch = create_test_switch();
        let mut interfaces = std::collections::HashMap::new();
        interfaces.insert("port5".to_string(), PortInterfaceInfo {
            description: None,
            native_vlan: Some(10),
            allowed_vlans: vec![10],
        });
        let ports = switch.build_ports(interfaces, std::collections::HashMap::new());
        let p = &ports[0];
        assert!(p.enabled, "default physical state should be enabled");
        assert!(p.poe_enabled, "port 5 is PoE-capable, so the fallback should be enabled");
        assert_eq!(p.speed_duplex, SpeedDuplex::Auto);
    }

    #[test]
    fn test_parse_switch_mirrors_both_direction() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch mirror",
            "    edit 1",
            "        set status active",
            "        set dst port22",
            "        set src-ingress port15",
            "        set src-egress port15",
            "    next",
            "end",
        ];
        let mirrors = switch.parse_switch_mirrors(&lines);
        assert_eq!(mirrors.len(), 1);
        let m = &mirrors[0];
        assert_eq!(m.session_id, "1");
        assert_eq!(m.destination_port, "22");
        assert_eq!(m.source_ports, vec!["15".to_string()]);
        assert_eq!(m.direction, MirrorDirection::Both);
    }

    #[test]
    fn test_parse_switch_mirrors_rx_only() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch mirror",
            "    edit 1",
            "        set dst port22",
            "        set src-ingress port15 port16",
            "    next",
            "end",
        ];
        let mirrors = switch.parse_switch_mirrors(&lines);
        assert_eq!(mirrors[0].direction, MirrorDirection::Rx);
        assert_eq!(mirrors[0].source_ports, vec!["15".to_string(), "16".to_string()]);
    }

    #[test]
    fn test_parse_switch_mirrors_ignores_incomplete_session() {
        // A session with no dst/src configured yet (or only a status line)
        // must not be reported as a real mirror.
        let switch = create_test_switch();
        let lines = vec![
            "config switch mirror",
            "    edit 1",
            "        set status active",
            "    next",
            "end",
        ];
        assert!(switch.parse_switch_mirrors(&lines).is_empty());
    }

    #[test]
    fn test_parse_switch_mirrors_none_when_no_sessions() {
        let switch = create_test_switch();
        let lines = vec!["config switch mirror", "end"];
        assert!(switch.parse_switch_mirrors(&lines).is_empty());
    }

    #[test]
    fn test_parse_snmp_community_with_trap_receivers_and_events() {
        let switch = create_test_switch();
        let lines = vec![
            "config system snmp community",
            "    edit 1",
            "        set name \"public\"",
            "        set status enable",
            "        set query-v1-status enable",
            "        set query-v2c-status enable",
            "        set trap-v1-status enable",
            "        set trap-v2c-status enable",
            "        set events mac-notify link-up-down",
            "        config hosts",
            "            edit 1",
            "                set ip 192.168.1.1",
            "                set interface internal",
            "            next",
            "        end",
            "    next",
            "end",
        ];
        let snmp = switch.parse_snmp_community(&lines).expect("SNMP should be configured");
        assert_eq!(snmp.communities.len(), 1);
        assert_eq!(snmp.communities[0].name, "public");
        assert_eq!(snmp.trap_receivers.len(), 1);
        assert_eq!(snmp.trap_receivers[0].host, "192.168.1.1");
        assert_eq!(snmp.trap_receivers[0].community, "public");
        assert_eq!(snmp.enabled_traps, vec![TrapType::MacNotify, TrapType::LinkChange]);
    }

    #[test]
    fn test_parse_snmp_community_multiple_communities_no_traps() {
        let switch = create_test_switch();
        let lines = vec![
            "config system snmp community",
            "    edit 1",
            "        set name \"public\"",
            "        set status enable",
            "    next",
            "    edit 2",
            "        set name \"private\"",
            "        set status enable",
            "    next",
            "end",
        ];
        let snmp = switch.parse_snmp_community(&lines).unwrap();
        let names: Vec<&str> = snmp.communities.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["public", "private"]);
        assert!(snmp.trap_receivers.is_empty());
    }

    #[test]
    fn test_parse_snmp_community_none_when_not_configured() {
        let switch = create_test_switch();
        let lines = vec!["config system snmp community", "end"];
        assert!(switch.parse_snmp_community(&lines).is_none());
    }

    #[test]
    fn test_parse_snmp_community_indices_single() {
        // Regression: real hardware shipped a factory-default "public"
        // community at index 1 that our desired config never declared.
        // Removing it requires `delete 1`, not `delete public` — FortiOS's
        // `config system snmp community` is index-based, and a bare `delete
        // <name>` is silently a no-op (confirmed: the community was still
        // present on the very next read).
        let lines = vec![
            "config system snmp community",
            "    edit 1",
            "        set name \"public\"",
            "    next",
            "end",
        ];
        let indices = FortiswitchSwitch::parse_snmp_community_indices(&lines);
        assert_eq!(indices.get("public"), Some(&1));
    }

    #[test]
    fn test_parse_snmp_community_indices_multiple() {
        let lines = vec![
            "config system snmp community",
            "    edit 1",
            "        set name \"public\"",
            "    next",
            "    edit 2",
            "        set name \"private\"",
            "    next",
            "end",
        ];
        let indices = FortiswitchSwitch::parse_snmp_community_indices(&lines);
        assert_eq!(indices.get("public"), Some(&1));
        assert_eq!(indices.get("private"), Some(&2));
    }

    #[test]
    fn test_parse_snmp_community_indices_ignores_host_entries() {
        // The nested "config hosts" block also has "edit <N>" entries (trap
        // receiver hosts) that must not be mistaken for community indices.
        let lines = vec![
            "config system snmp community",
            "    edit 1",
            "        set name \"public\"",
            "        config hosts",
            "            edit 1",
            "                set ip 192.168.1.1",
            "            next",
            "        end",
            "    next",
            "end",
        ];
        let indices = FortiswitchSwitch::parse_snmp_community_indices(&lines);
        assert_eq!(indices.len(), 1);
        assert_eq!(indices.get("public"), Some(&1));
    }

    #[test]
    fn test_parse_snmp_community_indices_empty_when_not_configured() {
        let lines = vec!["config system snmp community", "end"];
        assert!(FortiswitchSwitch::parse_snmp_community_indices(&lines).is_empty());
    }

    #[test]
    fn test_denormalize_port_id() {
        assert_eq!(FortiswitchSwitch::denormalize_port_id("port1"), "1");
        assert_eq!(FortiswitchSwitch::denormalize_port_id("port24"), "24");
        assert_eq!(FortiswitchSwitch::denormalize_port_id("1"), "1");
    }

    #[test]
    fn test_parse_speed_from_fortiswitch_round_trips() {
        let switch = create_test_switch();
        for speed in [
            SpeedDuplex::Auto, SpeedDuplex::TenHalf, SpeedDuplex::TenFull,
            SpeedDuplex::HundredHalf, SpeedDuplex::HundredFull,
            SpeedDuplex::ThousandFull, SpeedDuplex::TenGFull,
        ] {
            let written = switch.convert_speed_to_fortiswitch(&speed);
            assert_eq!(FortiswitchSwitch::parse_speed_from_fortiswitch(&written), speed);
        }
    }

    #[test]
    fn test_parse_trap_type_from_fortiswitch_round_trips() {
        let switch = create_test_switch();
        for trap in [TrapType::MacNotify, TrapType::LinkChange, TrapType::All] {
            let written = switch.convert_trap_type_to_fortiswitch(&trap);
            assert_eq!(FortiswitchSwitch::parse_trap_type_from_fortiswitch(&written), Some(trap));
        }
    }

    // ---- session reuse (resume_session) against a fake console ----

    use crate::ssh::fake_console::{FakeConsole, Mode};

    #[test]
    fn fortiswitch_opts_in_to_session_reuse() {
        assert!(create_test_switch().supports_session_reuse());
    }

    #[tokio::test]
    async fn resume_session_resets_cli_context_on_a_live_console() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));

        switch.resume_session().await.expect("live session resumes");

        assert_eq!(
            console.commands(),
            vec!["end".to_string()],
            "must leave any config block and send nothing else"
        );
    }

    #[tokio::test]
    async fn resume_session_fails_on_an_expired_session_so_the_pool_reopens() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.resume_session().await.expect("fresh session resumes");

        // The switch's idle timeout logs the console out between operations.
        console.set_mode(Mode::Terminated);
        assert!(switch.resume_session().await.is_err());
    }

    #[tokio::test]
    async fn resume_session_fails_without_an_open_session() {
        let mut switch = create_test_switch();
        assert!(switch.resume_session().await.is_err());
    }

    #[tokio::test]
    async fn a_session_that_timed_out_is_not_kept_for_reuse() {
        let (mut client, _console) = FakeConsole::spawn(Mode::LoggedIn);
        client.stall_output();
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        assert!(switch.supports_session_reuse());

        let commands = ["show version".to_string()];
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), switch.execute_raw_commands(&commands))
            .await
            .expect("serial I/O is unbounded");
        assert!(outcome.is_err());

        assert!(!switch.supports_session_reuse(), "the pool closes it on release");
        assert!(switch.resume_session().await.is_err());
    }

    #[tokio::test]
    async fn an_ssh_session_whose_prompt_wait_timed_out_is_not_kept_for_reuse() {
        use crate::ssh::fake_server::{FakeServer, Script};

        let server = FakeServer::spawn(Script::default()).await;
        let mut client = SshClient::new("127.0.0.1".to_string(), server.port);
        let mut creds = create_test_switch().config.credentials().clone();
        creds.connection_type = ConnectionType::Ssh;
        creds.password = Some("password".to_string());
        creds.serial_device = None;
        client.connect_with_credentials(&creds).await.expect("fake server accepts");
        // Nothing was sent, so no prompt can come; `end` would still pass.
        assert!(client.wait_for_prompt(1).await.is_err());

        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Ssh(client));

        assert!(!switch.supports_session_reuse(), "the pool closes it on release");
        assert!(switch.resume_session().await.is_err());
    }

    #[tokio::test]
    async fn execute_raw_commands_reports_a_command_the_switch_refuses() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        console.set_output(
            "set poe-status",
            "command parse error before 'poe-status'\r\nCommand fail. Return code -61\r\n",
        );
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));

        let commands = switch.poe_disable_commands("port5");
        let err = switch
            .execute_raw_commands(&commands)
            .await
            .expect_err("a refused command must not be reported as done");

        assert!(err.to_string().contains("command parse error"), "the switch's own text must reach the caller: {err}");
    }

    #[tokio::test]
    async fn execute_raw_commands_passes_accepted_commands() {
        let (client, _console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));

        let commands = switch.poe_disable_commands("port5");
        let outputs = switch.execute_raw_commands(&commands).await.expect("accepted commands succeed");

        assert_eq!(outputs.len(), commands.len());
    }

    #[tokio::test]
    async fn apply_snmp_diff_never_logs_community_strings() {
        use crate::models::{SnmpAccess, SnmpCommunity, SnmpStateDiff};
        let (logs, _installed) = crate::ssh::fake_console::capture_logs();
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_community_indices.insert("s3cret-removed".to_string(), 7);

        let diff = SnmpStateDiff {
            communities_to_add: vec![SnmpCommunity::new("s3cret-added".to_string(), SnmpAccess::Unrestricted)],
            communities_to_remove: vec!["s3cret-removed".to_string()],
            communities_to_update: vec![SnmpCommunity::new("s3cret-updated".to_string(), SnmpAccess::Operator)],
            ..Default::default()
        };
        switch.apply_snmp_diff(&diff).await.expect("apply over fake console");

        let sent = console.commands().join("\n");
        assert!(sent.contains("s3cret-added"), "the switch must still get the real community: {sent}");
        let text = logs.text();
        for secret in ["s3cret-added", "s3cret-removed", "s3cret-updated"] {
            assert!(!text.contains(secret), "{secret} leaked into logs:\n{text}");
        }
    }

    // ========== SNMP: allowed hosts, prerequisites, index handling ==========

    const COMMUNITY_WITH_ALLOWED_HOST: &str = "\
config system snmp community
    edit 100
        config hosts
            edit 1
                set ip 192.0.2.1 255.255.255.255
            next
        end
        set name \"poll-community\"
        set trap-v1-status disable
        set trap-v2c-status disable
    next
end
";

    const COMMUNITY_WITH_TRAP_RECEIVER: &str = "\
config system snmp community
    edit 1
        config hosts
            edit 1
                set ip 192.0.2.50 255.255.255.255
            next
        end
        set name \"trap-community\"
    next
end
";

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    fn community_with_hosts(name: &str, hosts: &[&str]) -> SnmpCommunity {
        let mut c = SnmpCommunity::new(name, SnmpAccess::Operator);
        c.allowed_hosts = hosts.iter().map(|h| crate::models::AllowedHost::try_from(h.to_string()).unwrap()).collect();
        c
    }

    #[test]
    fn parse_reads_allowed_hosts_for_a_community_whose_traps_are_disabled() {
        let switch = create_test_switch();
        let parsed = switch.parse_snmp_community(&lines(COMMUNITY_WITH_ALLOWED_HOST)).unwrap();

        assert_eq!(parsed.communities.len(), 1);
        assert_eq!(parsed.communities[0].name, "poll-community");
        assert_eq!(
            parsed.communities[0].allowed_hosts,
            vec![crate::models::AllowedHost::Network("192.0.2.1".to_string())]
        );
        assert!(parsed.trap_receivers.is_empty(), "a query allow-list is not a trap receiver");
    }

    #[test]
    fn parse_still_reads_hosts_as_trap_receivers_when_traps_are_enabled() {
        let switch = create_test_switch();
        let parsed = switch.parse_snmp_community(&lines(COMMUNITY_WITH_TRAP_RECEIVER)).unwrap();

        assert_eq!(parsed.trap_receivers.len(), 1);
        assert_eq!(parsed.trap_receivers[0].host, "192.0.2.50");
        assert_eq!(parsed.trap_receivers[0].community, "trap-community", "name comes after the hosts block");
        assert!(parsed.communities[0].allowed_hosts.is_empty());
    }

    #[test]
    fn parse_sysinfo_reports_whether_snmp_is_enabled() {
        assert!(FortiswitchSwitch::parse_snmp_sysinfo_enabled(&lines(
            "config system snmp sysinfo\n    set status enable\nend\n"
        )));
        assert!(!FortiswitchSwitch::parse_snmp_sysinfo_enabled(&lines("config system snmp sysinfo\nend\n")));
        assert!(!FortiswitchSwitch::parse_snmp_sysinfo_enabled(&lines("")));
    }

    const INTERFACES: &str = "\
config system interface
    edit \"mgmt\"
        set ip 198.51.100.5 255.255.255.0
        set allowaccess ping ssh
    next
    edit \"internal\"
        set mode dhcp
        set allowaccess ping https ssh
        set secondary-IP enable
        config secondaryip
            edit 1
                set ip 192.168.1.99 255.255.255.0
                set allowaccess ping https ssh
            next
            edit 2
                set ip 192.168.1.100 255.255.255.0
                set allowaccess ping https
            next
        end
    next
end
";

    #[test]
    fn mgmt_access_finds_the_secondary_address_that_owns_the_management_ip() {
        let found = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "192.168.1.100").unwrap();
        assert_eq!(found.interface, "internal");
        assert_eq!(found.secondary_index, Some(2));
        assert_eq!(found.allowaccess, vec!["ping".to_string(), "https".to_string()]);
    }

    #[test]
    fn mgmt_access_finds_a_primary_address_and_none_for_unknown_ips() {
        let found = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "198.51.100.5").unwrap();
        assert_eq!((found.interface.as_str(), found.secondary_index), ("mgmt", None));
        assert!(FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "203.0.113.9").is_none());
    }

    #[test]
    fn prerequisites_enable_sysinfo_and_append_snmp_without_dropping_existing_access() {
        let access = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "192.168.1.100");
        let commands = FortiswitchSwitch::snmp_prerequisite_commands(Some(false), &access);

        assert_eq!(
            commands,
            vec![
                "config system snmp sysinfo", "set status enable", "end",
                "config system interface", "edit \"internal\"", "config secondaryip", "edit 2",
                "set allowaccess ping https snmp", "next", "end", "next", "end",
            ]
        );
    }

    #[test]
    fn prerequisites_are_empty_when_everything_is_already_on() {
        let mut access = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "198.51.100.5");
        access.as_mut().unwrap().allowaccess.push("snmp".to_string());
        assert!(FortiswitchSwitch::snmp_prerequisite_commands(Some(true), &access).is_empty());
    }

    #[test]
    fn prerequisites_for_a_primary_address_edit_the_interface_directly() {
        let access = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "198.51.100.5");
        let commands = FortiswitchSwitch::snmp_prerequisite_commands(Some(true), &access);
        assert_eq!(
            commands,
            vec!["config system interface", "edit \"mgmt\"", "set allowaccess ping ssh snmp", "next", "end"]
        );
    }

    #[test]
    fn free_index_starts_at_100_and_skips_occupied_ones() {
        let occupied = |v: &[u32]| v.iter().copied().collect::<std::collections::HashSet<u32>>();
        assert_eq!(FortiswitchSwitch::free_snmp_index(&occupied(&[])), 100);
        assert_eq!(FortiswitchSwitch::free_snmp_index(&occupied(&[100])), 101);
        assert_eq!(FortiswitchSwitch::free_snmp_index(&occupied(&[1, 100, 101, 103])), 102);
    }

    #[test]
    fn community_block_without_hosts_keeps_the_existing_trap_defaults() {
        let block = FortiswitchSwitch::snmp_community_block(100, &SnmpCommunity::new("plain", SnmpAccess::Operator)).unwrap();
        assert_eq!(
            block,
            vec![
                "edit 100", "set name \"plain\"", "set status enable", "set query-v1-status enable",
                "set query-v2c-status enable", "set trap-v1-status enable", "set trap-v2c-status enable", "next",
            ]
        );
    }

    #[test]
    fn community_block_with_hosts_restricts_queries_and_does_not_send_traps() {
        let block = FortiswitchSwitch::snmp_community_block(
            101,
            &community_with_hosts("poll", &["192.0.2.1", "192.0.2.0/24"]),
        )
        .unwrap();
        assert_eq!(
            block,
            vec![
                "edit 101", "set name \"poll\"", "set status enable", "set query-v1-status enable",
                "set query-v2c-status enable", "set trap-v1-status disable", "set trap-v2c-status disable",
                "config hosts", "edit 1", "set ip 192.0.2.1 255.255.255.255", "next",
                "edit 2", "set ip 192.0.2.0 255.255.255.0", "next", "end", "next",
            ]
        );
    }

    #[test]
    fn community_block_rejects_what_the_switch_cannot_express() {
        assert!(FortiswitchSwitch::snmp_community_block(100, &community_with_hosts("v6", &["2001:db8::1"])).is_err());
        let mut unresolved = SnmpCommunity::new("auto", SnmpAccess::Operator);
        unresolved.allowed_hosts = vec![crate::models::AllowedHost::Auto];
        assert!(FortiswitchSwitch::snmp_community_block(100, &unresolved).is_err());
    }

    fn position(sent: &[String], command: &str) -> usize {
        sent.iter().position(|c| c == command).unwrap_or_else(|| panic!("{command:?} was not sent: {sent:?}"))
    }

    #[tokio::test]
    async fn adding_a_community_never_reuses_the_index_of_one_that_stays() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_community_indices.insert("stays".to_string(), 100);

        let diff = crate::models::SnmpStateDiff {
            communities_to_add: vec![SnmpCommunity::new("new-one", SnmpAccess::Operator)],
            ..Default::default()
        };
        switch.apply_snmp_diff(&diff).await.unwrap();

        let sent = console.commands();
        assert!(sent.contains(&"edit 101".to_string()), "new community must take a free index: {sent:?}");
        assert!(!sent.contains(&"edit 100".to_string()), "must not overwrite the community at index 100: {sent:?}");
    }

    #[tokio::test]
    async fn updating_a_community_rewrites_its_own_index_and_never_index_1() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_community_indices.insert("first".to_string(), 1);
        switch.snmp_community_indices.insert("poll".to_string(), 100);

        let diff = crate::models::SnmpStateDiff {
            communities_to_update: vec![community_with_hosts("poll", &["192.0.2.9"])],
            ..Default::default()
        };
        switch.apply_snmp_diff(&diff).await.unwrap();

        let sent = console.commands();
        // (`edit 1` also appears inside `config hosts`; what matters is which
        // community entry carries the name.)
        let name_at = position(&sent, "set name \"poll\"");
        assert_eq!(sent[name_at - 1], "edit 100", "community must be rewritten at its own index: {sent:?}");
        assert!(!sent.contains(&"delete 1".to_string()), "must not touch the community at index 1: {sent:?}");
        assert!(position(&sent, "delete 100") < position(&sent, "edit 100"), "delete then re-add at its own index: {sent:?}");
        assert!(sent.contains(&"set ip 192.0.2.9 255.255.255.255".to_string()), "new host missing: {sent:?}");
    }

    #[tokio::test]
    async fn adding_a_community_first_makes_sure_snmp_is_reachable() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_sysinfo_enabled = Some(false);
        switch.mgmt_access = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "192.168.1.100");

        let diff = crate::models::SnmpStateDiff {
            communities_to_add: vec![community_with_hosts("poll", &["192.0.2.1"])],
            ..Default::default()
        };
        switch.apply_snmp_diff(&diff).await.unwrap();

        let sent = console.commands();
        assert!(position(&sent, "set status enable") < position(&sent, "edit 100"), "sysinfo before the community: {sent:?}");
        assert!(sent.contains(&"set allowaccess ping https snmp".to_string()), "allowaccess must be appended: {sent:?}");
    }

    #[tokio::test]
    async fn removing_communities_leaves_the_reachability_settings_alone() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_sysinfo_enabled = Some(false);
        switch.snmp_community_indices.insert("old".to_string(), 100);

        let diff = crate::models::SnmpStateDiff { communities_to_remove: vec!["old".to_string()], ..Default::default() };
        switch.apply_snmp_diff(&diff).await.unwrap();

        let sent = console.commands();
        assert!(sent.contains(&"delete 100".to_string()));
        assert!(!sent.iter().any(|c| c.contains("allowaccess") || c == "config system snmp sysinfo"), "{sent:?}");
    }

    #[test]
    fn at_most_three_communities_fit_on_a_fortiswitch() {
        let mut switch = create_test_switch();
        let community = |n: &str| SnmpCommunity::new(n, SnmpAccess::Operator);
        switch.config.snmp = Some(SnmpConfig {
            communities: vec![community("a"), community("b"), community("c")],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        });
        assert!(switch.validate_configuration().is_ok());

        switch.config.snmp.as_mut().unwrap().communities.push(community("d"));
        let err = switch.validate_configuration().unwrap_err().to_string();
        assert!(err.contains("3") && err.contains("communit"), "unhelpful error: {err}");
        assert!(!err.contains("\"d\"") && !err.contains(" d "), "must not echo community strings: {err}");
    }

    #[test]
    fn unsupported_allowed_hosts_fail_validation_before_anything_is_sent() {
        let mut switch = create_test_switch();
        switch.config.snmp = Some(SnmpConfig {
            communities: vec![community_with_hosts("v6", &["2001:db8::1"])],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        });
        assert!(switch.validate_configuration().unwrap_err().to_string().contains("IPv6"));
    }

    #[test]
    fn access_cannot_be_read_back_so_parsed_communities_adopt_the_desired_access() {
        let desired = SnmpConfig {
            communities: vec![SnmpCommunity::new("kept", SnmpAccess::Operator)],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        };
        let mut parsed = SnmpConfig {
            communities: vec![
                SnmpCommunity::new("kept", SnmpAccess::Unrestricted),
                SnmpCommunity::new("unknown", SnmpAccess::Unrestricted),
            ],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        };
        FortiswitchSwitch::adopt_desired_access(&mut parsed, &desired);
        assert_eq!(parsed.communities[0].access, SnmpAccess::Operator);
        assert_eq!(parsed.communities[1].access, SnmpAccess::Unrestricted);
    }

    #[tokio::test]
    async fn first_time_snmp_config_also_enables_reachability_and_the_hosts_list() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        switch.snmp_sysinfo_enabled = Some(false);
        switch.mgmt_access = FortiswitchSwitch::parse_mgmt_access(&lines(INTERFACES), "192.168.1.100");
        let snmp = SnmpConfig {
            communities: vec![community_with_hosts("poll", &["192.0.2.1"])],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        };

        switch.configure_snmp(&snmp).await.unwrap();

        let sent = console.commands();
        assert!(position(&sent, "set status enable") < position(&sent, "edit 1"), "sysinfo before communities: {sent:?}");
        assert!(sent.contains(&"set allowaccess ping https snmp".to_string()), "{sent:?}");
        assert!(sent.contains(&"set trap-v1-status disable".to_string()), "{sent:?}");
        assert!(sent.contains(&"set ip 192.0.2.1 255.255.255.255".to_string()), "{sent:?}");
    }

    #[tokio::test]
    async fn too_many_communities_are_rejected_before_any_command_is_sent() {
        let (client, console) = FakeConsole::spawn(Mode::LoggedIn);
        let mut switch = create_test_switch();
        switch.client = Some(ConnectionClient::Serial(client));
        let community = |n: &str| SnmpCommunity::new(n, SnmpAccess::Operator);
        let snmp = SnmpConfig {
            communities: vec![community("a"), community("b"), community("c"), community("d")],
            trap_receivers: vec![],
            enabled_traps: vec![], reads: None,
        };

        assert!(switch.configure_snmp(&snmp).await.is_err());
        assert!(console.commands().is_empty(), "nothing may be sent: {:?}", console.commands());
    }

    #[test]
    fn auto_allowed_hosts_are_resolved_when_the_vendor_is_built() {
        let mut config = create_test_config();
        config.management_ip = Some("127.0.0.1".to_string());
        let mut community = SnmpCommunity::new("poll", SnmpAccess::Operator);
        community.allowed_hosts = vec![crate::models::AllowedHost::Auto];
        config.snmp = Some(SnmpConfig { communities: vec![community], trap_receivers: vec![], enabled_traps: vec![], reads: None });

        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);

        let hosts = &switch.config.snmp.as_ref().unwrap().communities[0].allowed_hosts;
        assert_eq!(hosts, &vec![crate::models::AllowedHost::Network("127.0.0.1".to_string())]);
    }

    #[test]
    fn the_service_read_community_counts_towards_the_three_a_fortiswitch_holds() {
        let mut switch = create_test_switch();
        let community = |n: &str| SnmpCommunity::new(n, SnmpAccess::Operator);
        switch.config.snmp = Some(SnmpConfig {
            communities: vec![community("a"), community("b"), community("c")],
            trap_receivers: vec![],
            enabled_traps: vec![],
            reads: Some(crate::models::SnmpReads {
                mode: crate::models::SnmpReadsMode::Auto,
                community: Some(community("service")),
            }),
        });

        let err = switch.validate_configuration().unwrap_err().to_string();
        assert!(err.contains("at most 3") && err.contains("4"), "unhelpful error: {err}");

        switch.config.snmp.as_mut().unwrap().reads.as_mut().unwrap().mode = crate::models::SnmpReadsMode::Off;
        assert!(switch.validate_configuration().is_ok(), "reads off: only the listed three");
    }

    // ---- management address leased over DHCP (as on the real 124F's vlan42) ----

    /// The shape of the real IT-02876 switch: `internal` has a static
    /// secondary only, and `vlan42` holds the management address as a DHCP
    /// lease that `show system interface` does not print.
    const DHCP_INTERFACES: &str = "\
config system interface
    edit \"internal\"
        set mode dhcp
        set allowaccess ping https ssh
        set secondary-IP enable
        config secondaryip
            edit 1
                set ip 192.168.1.99 255.255.255.0
                set allowaccess ping https ssh
            next
        end
    next
    edit \"vlan42\"
        set mode dhcp
        set allowaccess ping
        set description \"Management VLAN\"
        set vlanid 42
        set interface \"internal\"
    next
end
";

    const GET_INTERFACES: &str = "\
== [ internal ]
name: internal    mode: dhcp    ip: 0.0.0.0 0.0.0.0   status: up    type: physical   mtu-override: disable
== [ vlan42 ]
name: vlan42    mode: dhcp    ip: 192.0.2.2 255.255.255.0   status: up    netmask: 24   type: vlan   mtu-override: disable
";

    #[test]
    fn get_system_interface_yields_each_interfaces_address() {
        let addresses = FortiswitchSwitch::parse_interface_addresses(&lines(GET_INTERFACES));
        assert_eq!(addresses.get("vlan42").map(String::as_str), Some("192.0.2.2"));
        assert_eq!(addresses.get("internal").map(String::as_str), Some("0.0.0.0"));
        assert_eq!(addresses.len(), 2);
    }

    #[test]
    fn a_leased_management_address_is_found_through_get_system_interface() {
        let leases = FortiswitchSwitch::parse_interface_addresses(&lines(GET_INTERFACES));
        let found = FortiswitchSwitch::resolve_mgmt_access(&lines(DHCP_INTERFACES), &leases, "192.0.2.2").unwrap();
        assert_eq!(found.interface, "vlan42");
        assert_eq!(found.secondary_index, None);
        assert_eq!(found.allowaccess, vec!["ping".to_string()]);
    }

    #[test]
    fn snmp_is_appended_to_the_leasing_interface_without_dropping_ping() {
        let leases = FortiswitchSwitch::parse_interface_addresses(&lines(GET_INTERFACES));
        let access = FortiswitchSwitch::resolve_mgmt_access(&lines(DHCP_INTERFACES), &leases, "192.0.2.2");
        assert_eq!(
            FortiswitchSwitch::snmp_prerequisite_commands(Some(true), &access),
            vec!["config system interface", "edit \"vlan42\"", "set allowaccess ping snmp", "next", "end"]
        );
    }

    #[test]
    fn a_configured_address_wins_over_a_lease_lookup() {
        let mut leases = std::collections::HashMap::new();
        leases.insert("vlan42".to_string(), "192.168.1.99".to_string()); // same address as internal's secondary
        let found = FortiswitchSwitch::resolve_mgmt_access(&lines(DHCP_INTERFACES), &leases, "192.168.1.99").unwrap();
        assert_eq!((found.interface.as_str(), found.secondary_index), ("internal", Some(1)));
    }

    #[test]
    fn an_address_nobody_holds_is_still_unknown() {
        let leases = FortiswitchSwitch::parse_interface_addresses(&lines(GET_INTERFACES));
        assert!(FortiswitchSwitch::resolve_mgmt_access(&lines(DHCP_INTERFACES), &leases, "203.0.113.9").is_none());
        assert!(FortiswitchSwitch::resolve_mgmt_access(&lines(DHCP_INTERFACES), &leases, "0.0.0.0").is_none(), "an unset address is not a match");
    }

    // ---- port reset and PoE commands per model ----

    fn switch_for(model: crate::models::SwitchModel) -> FortiswitchSwitch {
        let mut config = create_test_config();
        config.model = Some(model);
        FortiswitchSwitch::new(config, RuntimeConfig::default(), false)
    }

    fn access_port(id: &str, poe: bool) -> Port {
        serde_yaml::from_str(&format!("port_id: \"{id}\"\nvlan: 1\nenabled: true\npoe_enabled: {poe}")).unwrap()
    }

    /// The commands of one `config switch <section>` block.
    fn section<'a>(commands: &'a [String], header: &str) -> &'a [String] {
        let start = commands.iter().position(|c| c == header).unwrap_or_else(|| panic!("no `{header}` in {commands:?}"));
        let len = commands[start..].iter().position(|c| c == "end").expect("block is closed");
        &commands[start..start + len]
    }

    #[test]
    fn reset_disables_the_port_through_physical_port_status_not_a_nonexistent_admin_setting() {
        // FortiOS has no `set admin` and rejects it, so before this the
        // unconfigured ports stayed up and the diff never converged.
        let commands = switch_for(crate::models::SwitchModel::Fortiswitch124F_FPOE)
            .generate_reset_commands(&["9".to_string(), "25".to_string()]);

        assert!(!commands.iter().any(|c| c.contains("admin")), "{commands:?}");
        let physical = section(&commands, "config switch physical-port");
        assert!(physical.windows(2).any(|w| w[0] == "edit port9" && w[1] == "set status down"), "{physical:?}");
        assert!(physical.iter().any(|c| c == "edit port25") && physical.iter().filter(|c| *c == "set status down").count() == 2);
        let interface = section(&commands, "config switch interface");
        assert!(interface.iter().any(|c| c == "set allowed-vlans 1"), "VLAN settings stay in the interface block");
        assert!(!interface.iter().any(|c| c.starts_with("set poe-status")), "poe-status is a physical-port setting: {interface:?}");
    }

    #[test]
    fn reset_re_enables_poe_only_on_ports_that_have_it() {
        let commands = switch_for(crate::models::SwitchModel::Fortiswitch124F_FPOE)
            .generate_reset_commands(&["9".to_string(), "25".to_string()]);
        let physical = section(&commands, "config switch physical-port");
        let port9 = physical.iter().position(|c| c == "edit port9").unwrap();
        let port25 = physical.iter().position(|c| c == "edit port25").unwrap();
        assert!(physical[port9..port25].iter().any(|c| c == "set poe-status enable"), "port 9 is PoE");
        assert!(!physical[port25..].iter().any(|c| c.starts_with("set poe-status")), "port 25 is an SFP+ uplink: {physical:?}");
    }

    #[test]
    fn a_model_without_poe_never_gets_poe_commands() {
        let switch = switch_for(crate::models::SwitchModel::Fortiswitch124E);
        let reset = switch.generate_reset_commands(&["9".to_string()]);
        let configure = switch.generate_port_commands(&[access_port("1", false), access_port("25", true)]);
        for c in reset.iter().chain(configure.iter()) {
            assert!(!c.contains("poe-status"), "the 124E has no PoE, but got `{c}`");
        }
        assert!(configure.iter().any(|c| c == "set status up"), "still configures status and speed");
    }

    #[test]
    fn a_poe_model_configures_poe_on_its_poe_ports_only() {
        let configure = switch_for(crate::models::SwitchModel::Fortiswitch124F_FPOE)
            .generate_port_commands(&[access_port("1", true), access_port("25", false)]);
        let physical = section(&configure, "config switch physical-port");
        let port1 = physical.iter().position(|c| c == "edit port1").unwrap();
        let port25 = physical.iter().position(|c| c == "edit port25").unwrap();
        assert!(physical[port1..port25].iter().any(|c| c == "set poe-status enable"));
        assert!(!physical[port25..].iter().any(|c| c.starts_with("set poe-status")), "{physical:?}");
    }

    // Real 124E (FortiSwitch 7.2.5) output: values are quoted and padded.
    #[test]
    fn mirror_values_printed_in_quotes_are_read_without_them() {
        let switch = create_test_switch();
        let lines = vec![
            "config switch mirror",
            "    edit \"1\"",
            "        set status active",
            "        set dst \"port23\"",
            "        set src-ingress \"port5\" \"port6\"         ",
            "        set src-egress \"port5\" \"port6\"         ",
            "    next",
            "end",
        ];
        let mirrors = switch.parse_switch_mirrors(&lines);
        assert_eq!(mirrors.len(), 1);
        assert_eq!(mirrors[0].destination_port, "23");
        assert_eq!(mirrors[0].source_ports, vec!["5".to_string(), "6".to_string()]);
        assert_eq!(mirrors[0].direction, MirrorDirection::Both);
    }

    fn dhcp_vlan(id: u16) -> Vlan {
        Vlan { id, name: format!("v{id}"), description: None, ip_config: VlanIpConfig::Dhcp }
    }

    #[test]
    fn the_management_vlan_interface_keeps_its_management_access_when_the_vlan_is_updated() {
        let mut config = create_test_config();
        config.management_vlan = Some(804);
        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);

        let commands = switch.generate_vlan_commands(&[dhcp_vlan(804), dhcp_vlan(900)]);

        let block = |id: u16| -> Vec<&String> {
            let start = commands.iter().position(|c| c == &format!("edit vlan{id}")).unwrap();
            commands[start..].iter().take_while(|c| *c != "end").collect()
        };
        assert!(block(804).iter().any(|c| *c == "set allowaccess ping https ssh snmp"), "{:?}", block(804));
        assert!(!block(804).iter().any(|c| *c == "set allowaccess ping"), "{:?}", block(804));
        assert!(block(900).iter().any(|c| *c == "set allowaccess ping"), "other VLANs stay ping-only");
    }

    #[test]
    fn the_tools_own_management_description_is_not_a_user_description() {
        let marker = MANAGEMENT_VLAN_DESCRIPTION;
        assert_eq!(vlan_description_from_device(Some(marker), None), None);
        assert_eq!(vlan_description_from_device(Some("Uplink"), None), Some("Uplink".to_string()));
        assert_eq!(vlan_description_from_device(None, Some("wanted")), Some("wanted".to_string()));
    }

    // Real 124E output (7.2.5): an any-host entry is printed as a bare `edit 1`
    // because 0.0.0.0 0.0.0.0 is the default and `show` omits defaults.
    #[test]
    fn a_bare_hosts_entry_with_traps_disabled_reads_back_as_any_host() {
        let switch = create_test_switch();
        let lines = vec![
            "config system snmp community",
            "    edit 100",
            "        config hosts",
            "            edit 1",
            "            next",
            "        end",
            "        set name \"public\"",
            "        set trap-v1-status disable",
            "        set trap-v2c-status disable",
            "    next",
            "end",
        ];
        let snmp = switch.parse_snmp_community(&lines).unwrap();
        assert_eq!(
            snmp.communities[0].allowed_hosts,
            vec![crate::models::AllowedHost::Network("0.0.0.0/0".to_string())]
        );
        assert!(snmp.trap_receivers.is_empty());
    }

    #[test]
    fn an_unrestricted_community_is_written_with_an_any_host_entry_and_no_traps() {
        let mut config = create_test_config();
        let mut community = SnmpCommunity::new("public", SnmpAccess::default());
        community.allowed_hosts = vec![];
        config.snmp = Some(SnmpConfig { communities: vec![community], trap_receivers: vec![], enabled_traps: vec![], reads: None });
        let switch = FortiswitchSwitch::new(config, RuntimeConfig::default(), false);

        let community = &switch.config.snmp.as_ref().unwrap().communities[0];
        let block = FortiswitchSwitch::snmp_community_block(100, community).unwrap();

        assert!(block.iter().any(|c| c == "set ip 0.0.0.0 0.0.0.0"), "{block:?}");
        assert!(block.iter().any(|c| c == "set trap-v1-status disable"), "{block:?}");
    }

    // ---- device hostname ----

    #[test]
    fn the_device_hostname_is_read_from_get_system_status() {
        let output = "Version: FortiSwitch-124E v7.2.5,build0453,230707 (GA)\r\nSerial-Number: S124EN5920012652\r\nHostname: S124EN5920012652\r\nMax VLANs: 4095\r\n";
        assert_eq!(FortiswitchSwitch::parse_status_hostname(output), Some("S124EN5920012652".to_string()));
        assert_eq!(FortiswitchSwitch::parse_status_hostname("no hostname here"), None);
    }

    #[test]
    fn hostname_commands_set_it_in_the_global_settings() {
        assert_eq!(
            FortiswitchSwitch::generate_hostname_commands("IT-03364"),
            Some(vec![
                "config system global".to_string(),
                "set hostname \"IT-03364\"".to_string(),
                "end".to_string(),
            ])
        );
    }

    #[test]
    fn a_hostname_fortios_would_refuse_is_never_sent() {
        for bad in ["", "has space", "quote\"d", "semi;colon", &"x".repeat(36)] {
            assert_eq!(FortiswitchSwitch::generate_hostname_commands(bad), None, "{bad:?}");
        }
        assert!(FortiswitchSwitch::generate_hostname_commands(&"x".repeat(35)).is_some());
    }

    #[test]
    fn the_command_preview_shows_a_hostname_change() {
        let switch = create_test_switch();
        let diff = StateDiff { hostname: Some("IT-03364".to_string()), ..Default::default() };
        let preview = switch.generate_commands_for_diff(&diff);
        assert!(preview.other_commands.iter().any(|c| c == "set hostname \"IT-03364\""), "{:?}", preview.other_commands);
    }

    #[test]
    fn a_hostname_fortios_would_refuse_counts_as_already_in_place() {
        assert_eq!(FortiswitchSwitch::state_hostname(Some("S124EN1".into()), Some("has space")), Some("has space".to_string()));
        assert_eq!(FortiswitchSwitch::state_hostname(Some("S124EN1".into()), Some("IT-03364")), Some("S124EN1".to_string()));
        assert_eq!(FortiswitchSwitch::state_hostname(None, Some("IT-03364")), None, "a device that reports none is never written to");
    }
}
