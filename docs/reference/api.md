# REST API Reference

The Switch Configurator provides a REST API for programmatic configuration management and monitoring.

## Base URL

By default, the API runs on port `4002`. This can be configured via the `--port` flag.

```
http://<host>:4002
```

## Authentication

Currently, the API does not implement authentication. It should be deployed behind a reverse proxy with appropriate authentication and authorization if exposed externally.

## Response Format

All responses are in JSON format. Successful responses include relevant data, while error responses follow this structure:

```json
{
  "error": "Error message description"
}
```

---

## Endpoints

### Health Check

Check if the service is running.

**Endpoint:** `GET /health`

**Response:** `200 OK`

```json
{
  "status": "ok",
  "service": "switch-configurator"
}
```

**Example:**

```bash
curl http://localhost:4002/health
```

---

### Service Status

Get detailed service status including recent operations, errors, and configuration metadata.

**Endpoint:** `GET /api/status`

**Response:** `200 OK`

```json
{
  "service": "switch-configurator",
  "version": "0.3.19",
  "status": "healthy",
  "uptime_seconds": 3600,
  "currently_configuring": [],
  "pending_config_reload": [],
  "configuration": {
    "loaded": true,
    "config_file": "/etc/switch-configurator/config.yaml",
    "switches_count": 5
  },
  "switches": [...],
  "recent_errors": []
}
```

**Key Fields:**
- `currently_configuring`: Array of switch IDs actively being configured (empty when idle)
- `pending_config_reload`: Array of switch IDs whose file-watcher or reload apply is waiting for its turn (it is also counted in `queued_operations`)

**Example:**

```bash
curl http://localhost:4002/api/status
```

---

### List Switches

List all configured switches with summary information.

**Endpoint:** `GET /switches`

**Response:** `200 OK`

```json
{
  "switches": [
    {
      "id": "aruba-office-01",
      "hostname": "aruba-switch-01",
      "model": "Aruba2930F",
      "management_ip": "192.168.1.10",
      "vlans": 5,
      "ports": 24
    },
    {
      "id": "cisco-core-01",
      "hostname": "cisco-core",
      "model": "CiscoCatalyst9300_24P_UPOE",
      "management_ip": "192.168.1.20",
      "vlans": 10,
      "ports": 24
    }
  ],
  "count": 2
}
```

**Fields:**
- `id` (string): Unique switch identifier used in configuration
- `hostname` (string): Switch hostname
- `model` (string): Switch model identifier
- `management_ip` (string): Management IP address
- `vlans` (number): Number of configured VLANs
- `ports` (number): Number of configured ports

**Example:**

```bash
curl http://localhost:4002/switches
```

---

### Apply Configuration (Async)

Apply the **in-memory** configuration to a specific switch. This does NOT re-read YAML files - it uses the configuration already loaded in memory.

**⚡ This endpoint is always asynchronous** - it returns immediately with `202 Accepted` and processes the configuration in the background. Poll `/api/status` to monitor progress.

**What it does:**
1. Validates switch exists in memory
2. Returns `202 Accepted` immediately
3. In background: Connects to the switch (SSH or serial)
4. In background: Retrieves current running configuration from the switch
5. In background: Computes diff between current and desired state
6. In background: Applies only necessary changes to the switch's running-config
7. In background: Saves to switch's startup-config (`write memory` - does NOT modify YAML files)

**When to use:**
- Re-push config to a switch that rebooted and lost its running config
- Retry after a failed apply attempt
- Apply to one specific switch without affecting others

**See also:** `POST /config/reload` to reload YAML from disk first.

**Endpoint:** `POST /switches/{id}/apply`

**Path Parameters:**
- `id` (string, required): Switch ID (from config `id` field - the unique identifier for multi-config merging)

**Response:**

**Accepted:** `202 ACCEPTED` - Configuration apply started

```json
{
  "status": "accepted",
  "message": "Configuration apply started for switch 'aruba-office-01'",
  "switch_id": "aruba-office-01",
  "poll_url": "/api/status",
  "hint": "Poll /api/status and check 'currently_configuring' array. When empty [], check switches[].last_result for the outcome."
}
```

**Errors:**

- `404 NOT FOUND` - Switch not found
```json
{
  "error": "Switch with id 'unknown-id' not found"
}
```

**Queueing:** a busy switch never rejects this request. It is accepted (`202`) and runs when the switch is free, in arrival order (see [Per-switch operation queue](#per-switch-operation-queue)). If its turn doesn't come within 10 minutes it is dropped and `last_result` records the failure.

**Monitoring Progress:**

Poll `/api/status` to check progress:
- `currently_configuring`: Array of switch IDs currently being configured (empty when idle)
- `pending_config_reload`: Array of switch IDs whose file-watcher or reload apply is waiting for its turn
- `switches[].last_result`: Shows the outcome after completion

```bash
# Poll status
curl http://localhost:4002/api/status | jq '{currently_configuring, switches: [.switches[] | {id, last_result}]}'
```

**Example:**

```bash
# Start async apply
curl -X POST http://localhost:4002/switches/aruba-office-01/apply
# Returns immediately with 202 Accepted

# Poll for completion
while true; do
  STATUS=$(curl -s http://localhost:4002/api/status)
  CONFIGURING=$(echo "$STATUS" | jq -r '.currently_configuring | length')
  if [ "$CONFIGURING" = "0" ]; then
    echo "Done! Checking result..."
    echo "$STATUS" | jq '.switches[] | select(.id == "aruba-office-01") | .last_result'
    break
  fi
  echo "Still configuring $CONFIGURING switch(es)..."
  sleep 2
done
```

**Notes:**
- This is an idempotent operation - running it multiple times will only apply changes when the current state differs from desired state
- The operation can take several seconds to minutes depending on switch response time and number of changes
- If connection or configuration fails, the switch state is left unchanged
- Configuration is automatically saved after successful application
- Multiple different switches can be configured in parallel
- Concurrent applies to the same switch are queued and run one after another
- **File watcher integration**: If the file watcher is applying to a switch, the apply waits its turn

---

### Per-switch operation queue

A switch handles one console session at a time (~10-14s each over serial). Operations that arrive while it is busy wait in a first-come-first-served line per switch instead of getting `409`:

| Operation | While busy | Gives up after |
|-----------|-----------|----------------|
| `apply`, `poe-reset`, `poe-on`, `poe-off` | `202` at once, runs in turn | 10 min (reported via `last_result` / SSE `failed`) |
| `mac-table` (cache miss), `port-status`, `config`, `preview-diff` without `current_state` | request waits | 90s, then `503` + `Retry-After` |
| `POST /config/reload`, `POST /switches/{id}/reload`, file watcher | `202` / in the background, runs in turn | never |
| Background mac-table refresher | skipped for that cycle | — |

`GET /api/status` lists switches with waiting operations in `queued_operations` (`{"switch-01": 2}`). A queued `mac-table` request re-checks the cache once it gets its turn, so requests that piled up behind a refresh are served from it without extra console sessions. The file watcher and both reload endpoints share one waiting apply per switch, with no time limit: changes and reloads made while it waits are covered by it, because it reads the configuration when its turn comes. Each switch waits on its own, so a busy one does not delay the others. If the switch fails validation by then, nothing is applied (see `validation_failures`); the next valid change applies it. Removing a switch [cancels its queue](#removed-switches).

**Session reuse (FortiSwitch):** the console session stays open between queued operations (one login for a burst) and is closed after 30s idle, so a lookup that arrives right behind another costs ~2s instead of ~12s. A stale or failed session is replaced automatically.

---

### Reload and Apply Configuration (Single Switch)

Reload configuration from YAML files on disk and apply to a **specific switch** only.

**⚡ This endpoint is always asynchronous** - it returns immediately with `202 Accepted` and processes the configuration in the background. Poll `/api/status` to monitor progress.

**What it does:**
1. Re-reads all YAML configuration files from disk
2. Merges configs (if using multi-config mode)
3. Updates in-memory config for the specified switch only
4. Returns `202 Accepted` immediately
5. In background: applies the configuration when the switch is free (see [Per-switch operation queue](#per-switch-operation-queue)). A busy switch is not refused

**It never removes a switch.** One that is gone from the files or fails validation answers `404` and keeps its running config; nothing is cancelled, and an apply already waiting for it still runs, with that config. Only this switch's `validation_failures` entry (in `/api/status`) is updated from the files, so an invalid switch is then listed there and still configured with its last valid config. `POST /config/reload` and the file watcher do take it out.

**When to use:**
- After manually editing YAML files and want to apply to just one switch
- To reload and apply config for one switch without affecting others
- Testing configuration changes on a single switch before rolling out to all

**Difference from other endpoints:**
| Endpoint | Reads YAML? | Applies to | Use case |
|----------|-------------|------------|----------|
| `POST /switches/{id}/apply` | No | One switch | Re-push in-memory config |
| `POST /switches/{id}/reload` | Yes | One switch | Reload YAML and apply to one |
| `POST /config/reload` | Yes | All switches | Reload YAML and apply to all |

**Endpoint:** `POST /switches/{id}/reload`

**Path Parameters:**
- `id` (string, required): Switch ID (from config `id` field)

**Response:**

**Accepted:** `202 ACCEPTED` - Configuration reload and apply started

```json
{
  "status": "accepted",
  "message": "Configuration reload and apply started for switch 'aruba-office-01'",
  "switch_id": "aruba-office-01",
  "poll_url": "/api/status",
  "hint": "Poll /api/status; the apply is finished when the switch is in neither 'currently_configuring' nor 'pending_config_reload'. Then check switches[].last_result for the outcome."
}
```

**Errors:**

- `404 NOT FOUND` - Switch not found in configuration files
```json
{
  "error": "Switch with id 'unknown-id' not found in configuration files"
}
```
```json
{
  "error": "Switch with id 'switch-01' failed validation: <reason>"
}
```

- `500 INTERNAL SERVER ERROR` - Configuration reload failed
```json
{
  "error": "Failed to reload configuration: Parse error at line 10"
}
```

**Example:**

```bash
# Reload YAML and apply to single switch
curl -X POST http://localhost:4002/switches/aruba-office-01/reload

# Poll for completion
while true; do
  STATUS=$(curl -s http://localhost:4002/api/status)
  CONFIGURING=$(echo "$STATUS" | jq -r '.currently_configuring | length')
  if [ "$CONFIGURING" = "0" ]; then
    echo "Done! Checking result..."
    echo "$STATUS" | jq '.switches[] | select(.id == "aruba-office-01") | .last_result'
    break
  fi
  echo "Still configuring..."
  sleep 2
done
```

---

### Get Running Configuration

Retrieve the current running configuration from a switch, including both raw config text and parsed state.

**Endpoint:** `GET /switches/{id}/config`

**Path Parameters:**
- `id` (string, required): Switch ID (from config `id` field)

**Response:**

**Success:** `200 OK`

```json
{
  "id": "aruba-office-01",
  "hostname": "aruba-switch-01",
  "model": "Aruba2930F",
  "management_ip": "192.168.1.10",
  "raw_config": "Running configuration:\n\n; J9779A Configuration Editor...\nhostname \"aruba-switch-01\"\nvlan 1\n   name \"DEFAULT_VLAN\"\n...",
  "parsed_state": {
    "vlans": [
      {"id": 1, "name": "DEFAULT_VLAN", "description": null, "ip_config": "none"},
      {"id": 10, "name": "management", "description": null, "ip_config": "dhcp"}
    ],
    "ports": [
      {"port_id": "1", "mode": "access", "vlan": 10, "allowed_vlans": [], "enabled": true, "poe_enabled": false, "mac_notify": false, "speed_duplex": "auto"}
    ],
    "port_mirrors": [],
    "snmp": {
      "communities": [{"name": "public", "access": "operator"}],
      "trap_receivers": [],
      "enabled_traps": []
    },
    "management_vlan": 10
  }
}
```

**Response Fields:**
- `id` (string): Switch identifier
- `hostname` (string): Switch hostname
- `model` (string): Switch model (e.g., `Aruba2930F`)
- `management_ip` (string): Management IP address
- `raw_config` (string): Raw `show running-config` output from the switch (vendor-specific format)
- `parsed_state` (object|null): Structured representation of the switch state, or `null` if parsing failed
  - `vlans`: Array of VLAN configurations
  - `ports`: Array of port configurations
  - `port_mirrors`: Array of port mirror/SPAN sessions
  - `snmp`: SNMP configuration (communities, traps, receivers)
  - `management_vlan`: Management VLAN ID if configured

**Errors:**

- `404 NOT FOUND` - Switch not found
```json
{
  "error": "Switch with id 'unknown-id' not found"
}
```

- `409 CONFLICT` - Switch is currently being configured (apply in progress)
```json
{
  "error": "Switch 'switch-01' is currently being configured",
  "switch_id": "switch-01"
}
```

- `500 INTERNAL SERVER ERROR` - Connection or retrieval failed
```json
{
  "error": "Connection failed: SSH connection timeout"
}
```

**Example:**

```bash
# Get running configuration with parsed state
curl http://localhost:4002/switches/aruba-office-01/config | jq

# Extract just the parsed VLANs
curl http://localhost:4002/switches/aruba-office-01/config | jq '.parsed_state.vlans'

# Extract just the parsed ports
curl http://localhost:4002/switches/aruba-office-01/config | jq '.parsed_state.ports'

# Save raw config to file for backup
curl http://localhost:4002/switches/aruba-office-01/config | jq -r '.raw_config' > backup.conf

# Compare desired vs actual VLANs
echo "=== Desired ===" && curl -s http://localhost:4002/switches/aruba-office-01/desired-config | jq '.vlans'
echo "=== Actual ===" && curl -s http://localhost:4002/switches/aruba-office-01/config | jq '.parsed_state.vlans'
```

**Notes:**
- This retrieves the **actual** running configuration from the switch hardware, not the desired configuration from YAML
- `parsed_state` has the same structure as `/switches/{id}/desired-config`, making comparison easy
- If parsing fails, `parsed_state` will be `null` but `raw_config` will still be available
- Useful for backup, verification, troubleshooting, and comparing desired vs actual state
- The `raw_config` format is vendor-specific (Aruba CLI, Cisco IOS, FortiSwitch CLI)
- Waits for its turn in the [switch's queue](#per-switch-operation-queue) and holds it for the whole console session: `503` + `Retry-After` after 90s, `404` if the switch is removed while it waits

---

### Preview Changes

The difference between a switch's state and its in-memory desired config, with the commands an apply would run. Nothing is changed.

**Endpoint:** `POST /switches/{id}/preview-diff`

**Body:** `{}` to read the switch, or `{"current_state": {...}}` (shaped like `parsed_state` of `GET /switches/{id}/config`) to compare against that instead.

**Response:** `200 OK` with `switch_id`, `has_changes`, `diff` and `commands`.

- Without `current_state` it waits for its turn like `GET /switches/{id}/config`: `503` + `Retry-After` after 90s, `404` if the switch is removed while it waits. With `current_state` it opens no session and never waits
- `404 NOT FOUND` for an unknown switch

---

### PoE Reset

Power-cycle PoE on a single port: disable, wait 3 seconds, re-enable. Always ends powered-on. Runs asynchronously; progress streams over `/api/events`.

**Endpoint:** `POST /switches/{id}/poe-reset/{port_id}`

**Path Parameters:**
- `id` (string, required): Switch ID
- `port_id` (string, required): Port identifier (e.g., `"5"`)

**Response:**

**Success:** `202 Accepted`

```json
{
  "status": "accepted",
  "message": "PoE reset started for port 5 on switch 'aruba-office-01'",
  "switch_id": "aruba-office-01",
  "port_id": "5",
  "hint": "Listen on /api/events for poe-reset stage events"
}
```

**Errors:**

- `404 NOT FOUND` - Switch not found
- `400 BAD REQUEST` - Switch model doesn't support PoE, port doesn't support PoE, or vendor not yet supported
- A busy switch queues the reset (it runs when the switch is free; the SSE `failed` stage reports it if the turn never comes within 10 minutes)

**SSE progress** (`/api/events`, event name `poe-reset`):

```json
{"event": "poe-reset", "data": {"switch_id": "aruba-office-01", "port_id": "5", "stage": "waiting", "detail": "2"}}
```

`stage` is one of `connecting` / `disabling` / `waiting` (with `detail` = seconds remaining) / `enabling` / `done` / `failed` (with `detail` = error message).

**Supported vendors:** Aruba, FortiSwitch. Cisco returns `400 BAD REQUEST` ("PoE reset not yet supported for Cisco switches").

---

### PoE On / PoE Off

Persistently turn PoE on or off for a single port — unlike PoE Reset, this does **not** power-cycle; the port is left in the requested state. Runs asynchronously; progress streams over `/api/events`.

**Endpoints:**
- `POST /switches/{id}/poe-on/{port_id}`
- `POST /switches/{id}/poe-off/{port_id}`

**Path Parameters:**
- `id` (string, required): Switch ID
- `port_id` (string, required): Port identifier

**Response:**

**Success:** `202 Accepted`

```json
{
  "status": "accepted",
  "message": "PoE off started for port 5 on switch 'aruba-office-01'",
  "switch_id": "aruba-office-01",
  "port_id": "5",
  "hint": "Listen on /api/events for poe-set stage events"
}
```

**Errors:** same as PoE Reset (`404`, `400`); a busy switch queues the request.

**SSE progress** (`/api/events`, event name `poe-set`):

```json
{"event": "poe-set", "data": {"switch_id": "aruba-office-01", "port_id": "5", "action": "off", "stage": "done"}}
```

`stage` is one of `connecting` / `setting` / `done` / `failed`; `action` is `"on"` or `"off"`.

**Supported vendors:** Aruba, FortiSwitch. Cisco returns `400 BAD REQUEST`.

**Example:**

```bash
# Power down an unused base station
curl -X POST http://localhost:4002/switches/it-02876-sw1/poe-off/5

# Bring it back
curl -X POST http://localhost:4002/switches/it-02876-sw1/poe-on/5
```

**Notes:**
- No bulk endpoint — to turn off multiple ports (e.g. a whole test setup's base stations), call this once per port.

---

### Metrics

`GET /metrics` serves the cached per-port facts in Prometheus text format (`text/plain; version=0.0.4`). It reads the same cache as `/port-status` and `/poe`, so a scrape never waits for a switch and never opens a console session; the data is as old as the last refresh (about 10 s for a switch with `snmp.reads`, otherwise up to 60 s). Raw facts only: no verdicts, and a switch with no cached data has no series at all.

| Metric | Labels | Meaning |
|---|---|---|
| `switch_port_status_age_seconds` | `switch` | seconds since the port status was read |
| `switch_port_link_up` | `switch`, `port` | 1 if the port has link |
| `switch_port_poe_admin_enabled` | `switch`, `port` | 1 if PoE is enabled on the port (the setting; SNMP only) |
| `switch_poe_budget_watts`, `switch_poe_consumption_watts`, `switch_poe_threshold_percent` | `switch` | the unit's PoE budget, what it supplies now, and the alarm threshold (percent of budget; SNMP only) |
| `switch_port_link_traps_total` | `switch`, `port`, `state` | link down / up traps received for the port (needs `--trap-listen`; kept across restarts when the service has a state file, otherwise counted since the start) |
| `switch_console_turn_overdue_seconds` | `switch` | how long the console turn has been held; only present while over the switch's `settings.turn_warn_after_secs` (default 600). Also logged as a warning, once per turn and again with the total when released. Nothing is cancelled or released. Not cached port data: it is current at each scrape |
| `switch_snmp_rewalks_total` | `switch` | extra SNMP walks needed because a result was short, since the service started (0 for a healthy agent) |
| `switch_port_poe_class` | `switch`, `port` | IEEE class (0-4) of the detected device; meaningful only while one is detected (SNMP only) |
| `switch_port_poe_mps_absent_total`, `..._invalid_signature_total`, `..._power_denied_total`, `..._overload_total`, `..._short_total` | `switch`, `port` | the switch's own PoE event counters since it started (SNMP only) |
| `switch_port_poe_state` | `switch`, `port`, `state` | state set over `disabled`, `searching`, `delivering`, `fault`, `test`, `unknown`: 1 for the current state (SNMP only) |

Time since the last link change is not exported: the 108F reports 0 for every port. Per-port watts are not exported either (not available over SNMP): use `GET /switches/{id}/poe-power`.

```yaml
scrape_configs:
  - job_name: switch-configurator
    static_configs: [{targets: ["localhost:4002"]}]
```

---

### SNMP traps (link changes)

Start the service with `--trap-listen <address:port>` (NixOS: `services.switch-configurator.trapListen = "0.0.0.0:1162";`; port 162 needs privileges, and the firewall is not opened for you) and point the switches' trap receivers at that address. Traps are matched to switches by their source address, which must be the switch's `management_ip` (v1/v2c do not authenticate it, so use this on a closed management network).

- A FortiSwitch sends the standard `linkDown` / `linkUp` traps about a second after a link changes (measured on a 108F-POE; `docs/learnings/snmp-fortiswitch.md`). It sends **no PoE trap**, so PoE state is still polled.
- Each one is counted per port, published as a `link-change` event on `/api/events` (`{"switch_id", "port_id": "port9", "state": "up" | "down", "source": "trap"}`) and makes that switch's port status refresh at once instead of at the next 10 s poll.
- The counts are raw facts, never a verdict: `GET /switches/{id}/poe` shows `link_traps: {port_id, down, up, last_state, last_at}` per port (`null` until a trap arrives), and `/metrics` has `switch_port_link_traps_total{switch, port, state}`. They are saved to the state file (`--state-file`; NixOS `stateFile`, default `/var/lib/switch-configurator/link-traps.json`) and so survive a restart; without one they count from the start of the process. A flapping port shows up as a counter that keeps rising; what rate matters is for the consumer to decide.
- FortiSwitch side: a community with `trap-v2c-status enable` and `trap-v2c-rport <port>`, and the service's address in its `config hosts`.

---

### PoE Power (watts)

`GET /switches/{id}/poe-power`: watts per PoE port, read from the console (FortiSwitch `get switch poe inline`, Aruba `show power-over-ethernet brief`, Cisco `show power inline`). SNMP has no per-port watts, so this takes the switch's console turn like any console read (a busy switch gives `503` + `Retry-After` after 90 s) and is not part of `/metrics`.

```json
{"switch_id": "lab-108f", "source": "console", "total_draw_watts": 3.9,
 "ports": [{"port_id": "port2", "enabled": true, "state": "Delivering", "class": 2, "reserved_watts": 15.4, "draw_watts": 3.9}]}
```

`reserved_watts` is the power set aside for the port (FortiSwitch max power, Aruba PSE reserved); `draw_watts` is what the device draws now. `400` for a model without PoE or a vendor without a listing, `502` when the switch prints no listing.

---

### PoE Batch

Turn PoE on, off or power-cycle several ports in one request. It runs on one console session and one turn of the switch's queue (so it is queued like `apply`), instead of one session per port.

**Endpoint:** `POST /switches/{id}/poe`

```json
{"action": "off", "ports": ["1", "2", "port3"]}
```

- `action`: `on`, `off` or `reset` (all ports off together, one 3 s wait, all ports on again).
- `ports`: 1 to 64 ports; `3` and `port3` are the same port and duplicates are dropped. The ports run in chunks of 16, each on its own turn of the switch's queue, so one big batch does not keep other requests waiting for minutes; each port's terminal event is sent when its chunk ends, and a `reset` powers the ports of one chunk off together.
- Everything is validated before anything runs: `404` unknown switch, `400` for an unknown action, an empty or blank list, more than 64 ports, a model without PoE, or ports without PoE (one error names **all** of them).
- `202 Accepted` echoes the normalised list: `{"status": "accepted", "switch_id", "action", "ports": [...], "hint"}`.

**Events** (`/api/events`): the per-port events are the same `poe-set` (on/off) and `poe-reset` events as the single-port endpoints, so existing listeners keep working, and every one now carries `status` (`in-progress`, `completed` or `failed`). For a batch the stages are `connecting`, `setting` (or `disabling`, `waiting` with the seconds left, `enabling`), `verifying`, then exactly one terminal event per port: stage `completed` or `failed` (`detail` holds the reason). A batch does **not** send the legacy `done` stage.

- `completed` means the PoE setting was read back from the switch as asked (FortiSwitch: `get switch poe inline`; Aruba: `show power-over-ethernet brief`; Cisco: `show power inline`; on the same console session, asked again for up to ~10 s because the switch applies the change a few seconds after accepting it). Power state is not part of it: an off or unplugged device is normal. If the read-back is not possible (a switch type without one, or the switch prints nothing usable) a port the switch accepted is `completed` with `detail` starting `not confirmed`. The console needs about 6 s per port, so a large batch takes minutes.
- `failed`: the switch refused the command, the setting did not change, or the session was lost (the remaining ports then fail with that reason, never silently skipped). A port whose disable fails during `reset` is turned back on before the batch carries on.
- After the last port a `poe-batch` event gives the summary: `{"switch_id", "action", "status", "completed": ["1"], "failed": [{"port_id": "2", "detail": "..."}]}`; `status` is `failed` if any port failed.
- `GET /switches/{id}/poe` shows each port's `last_operation` afterwards.

```bash
curl -X POST http://localhost:4002/switches/it-02876-sw1/poe \
  -H 'content-type: application/json' -d '{"action":"reset","ports":["1","2","3"]}'
```

---

### MAC Address Table Lookup

Query the switch's learned MAC-address table (FDB). Answers "what's physically wired to this port" — useful when multiple devices on the same VLAN/subnet are indistinguishable over IP alone. Synchronous (no SSE progress; the API waits for the switch and returns the result directly).

**Endpoint:** `GET /switches/{id}/mac-table`

**Query Parameters:**
- `fresh` (bool, optional, default `false`): bypass the cache and always fetch live from the switch.
- `max_age_seconds` (integer, optional): override the default cache TTL (60s) for this request.

**Path Parameters:**
- `id` (string, required): Switch ID

**Caching** (see [ADR-0001](../decisions/0001-cached-api-response-contract.md)): a live fetch takes ~11-13s on FortiSwitch over serial, expensive enough that a dashboard polling every few seconds would otherwise keep a near-constant session open on the switch's single exclusive serial device. Results are cached per switch for 60s by default, with a background refresher keeping the cache warm on that same interval (see below) so a real caller almost always hits cache instead of paying the live-fetch latency itself. Cache state is communicated via **standard HTTP caching headers**, not a bespoke JSON field — this endpoint follows RFC 9111/RFC 9110 rather than inventing its own contract:

| Header | Meaning |
|---|---|
| `ETag` | Opaque id that changes only when the cache entry is actually refreshed. Compare this, not the payload, to detect a real update. |
| `Age` | Seconds since the data was fetched. `0` on a fresh live fetch. |
| `Cache-Control: max-age=N` | The freshness lifetime (60s by default, or `?max_age_seconds=` if given). Combine with `Age` to compute remaining freshness. |
| `Last-Modified` | Absolute fetch timestamp (HTTP-date). |

Send `If-None-Match: "<etag>"` to get a `304 Not Modified` (headers only, no body) if the cache hasn't refreshed since that `ETag` — the standard way to poll cheaply without re-transferring `entries`/`raw_output` when nothing changed. `?fresh=true` always does a real fetch and never returns a `304`, even if `If-None-Match` happens to match.

**Background refresher**: a task proactively re-fetches every switch's mac-table once per TTL (60s), independent of any caller's request. It uses the exact same busy-flag guard as every other operational endpoint (`apply`, `poe-reset`, etc.) — if a switch is busy with something else when the refresher's turn comes, it simply skips that switch for the cycle rather than queueing (it never takes a turn from a real request); the next real request just pays the live-fetch cost once, same as if the refresher didn't exist. A switch that leaves the configuration loses its cache entry too ([Removed switches](#removed-switches)).

**Response:**

**Success:** `200 OK`

```
ETag: "b3f1c2a4-9e3d-4b1a-8f2e-1a2b3c4d5e6f"
Age: 4
Cache-Control: max-age=10
Last-Modified: Wed, 30 Sep 2026 13:24:55 GMT
```
```json
{
  "switch_id": "it-02876-sw1",
  "entries": [
    {"mac_address": "00:11:22:33:44:55", "vlan_id": 101, "port_id": "port1"}
  ],
  "raw_output": "MAC                VLAN  PORT\n00:11:22:33:44:55  101   port1\n..."
}
```

**Not modified:** `304 Not Modified` (same headers, empty body) — returned when `If-None-Match` matches the current cache entry's `ETag`.

**Response Fields:**
- `entries` (array): Best-effort parsed rows. `vlan_id` is `null` where the row has no numeric VLAN (Cisco's `All` rows).
- `raw_output` (string): The unparsed command output, always included — if the parser misses a row or the format differs from what was expected, the raw text is still there to read.

**Errors:**

- `404 NOT FOUND` - Switch not found
- `400 BAD REQUEST` - Vendor not yet supported
- `503 SERVICE UNAVAILABLE` - Switch stayed busy for 90s while this request waited its turn (`Retry-After` is set)
- `500 INTERNAL SERVER ERROR` - Connection failed, or the switch rejected the underlying CLI command (each vendor's known rejection marker is detected and surfaced as a real error rather than a false empty success — see Verification status below)

**Supported vendors and commands:**

| Vendor | Raw command | MAC notation | VLAN in output |
|---|---|---|---|
| FortiSwitch | `diagnose switch mac-address list` | colon-grouped (`00:11:22:33:44:55`) | yes |
| Aruba | `show mac-address` | two hyphen-separated halves (`001122-334455`) | yes |
| Cisco | `show mac address-table` | dot-grouped (`0011.2233.4455`) | yes |

**⚠️ Verification status:** FortiSwitch has been confirmed against real hardware (IT-02876-sw1, S124FF firmware, via provision@'s integration testing — both real MAC entries parsed correctly, including port_id). Aruba and Cisco, verified on lab switches over the serial console:

- Aruba 2530-8G-PoE+ (J9774A, YA.16.06.0006): learned rows parse, with port and VLAN. Aruba 2930F (WC.16.10.0023): same columns, but only an empty table and the `Invalid input:` rejection marker were seen.
- Cisco C9300-24U (IOS-XE 16.9.2): `STATIC` rows (`All` / `CPU` / `VlN`) and the `% Invalid input detected` rejection marker. No `DYNAMIC` row has been captured from hardware.

Not checked: trunk port names, other models and firmwares. `raw_output` is always included regardless, so a parsing gap doesn't hide the answer in the meantime.

**Example:**

```bash
# Find which port a MAC is on
curl -s http://localhost:4002/switches/it-02876-sw1/mac-table | jq '.entries[] | select(.mac_address == "00:11:22:33:44:55")'

# Force a live fetch, bypassing the cache
curl -s "http://localhost:4002/switches/it-02876-sw1/mac-table?fresh=true"

# Conditional poll: only pay the bandwidth cost when the data actually changed
etag=$(curl -sI http://localhost:4002/switches/it-02876-sw1/mac-table | grep -i '^etag:' | cut -d' ' -f2 | tr -d '\r')
curl -s -H "If-None-Match: $etag" http://localhost:4002/switches/it-02876-sw1/mac-table -w '%{http_code}\n'
```

---

### Port Status Lookup

Query live per-port operational status (link/speed/duplex/PoE) — distinct from `GET /switches/{id}/config`'s `parsed_state.ports`, which reflects *configured* state (admin enabled, PoE enabled) rather than real-time delivery. A port can be administratively enabled with PoE configured on and still be link-down or drawing zero power in reality. Useful for distinguishing a switch-side fault (port down, PoE not negotiating) from a fault in the attached device — e.g. when a MAC that should be there isn't showing up in the mac-table.

**Endpoint:** `GET /switches/{id}/port-status`

**Path Parameters:**
- `id` (string, required): Switch ID

**Query Parameters:**
- `fresh=true`: skip the cache and fetch live
- `max_age_seconds=N`: treat a cached result older than N seconds as stale (default 60)

**Data source (`?source=`):** `auto` (default), `snmp` or `console`. With `snmp.reads` switched on for the switch, `auto` reads over SNMP (about 0.1s, no console session, no queue turn) and falls back to the console if the switch doesn't answer; `console` never uses SNMP; `snmp` never falls back (`400` if reads aren't enabled for the switch, `502` if it doesn't answer). A live (uncached) answer carries `x-data-source: snmp|console`, and a fallback adds `x-data-source-fallback: snmp-unavailable` (details are in the service log). Over SNMP the `poe_status` field is filled in (`searching`, `delivering`, `disabled`, `fault`, ...) together with `poe_admin` (`enabled` / `disabled`, the PoE setting itself); the console path reports neither.

**Caching:** same contract as the mac-table lookup (see [`docs/decisions/0001-cached-api-response-contract.md`](../decisions/0001-cached-api-response-contract.md)): `ETag`, `Age`, `Cache-Control: max-age`, `Last-Modified`, and `304 Not Modified` for a matching `If-None-Match`. The background refresher fetches this together with the mac-table in one session every 60s; for a switch with `snmp.reads` a second refresher re-reads it over SNMP every 10s without taking the console turn. A normal request is answered from the cache in about a millisecond.

**Response:**

**Success:** `200 OK`

```json
{
  "switch_id": "it-02876-sw1",
  "entries": [
    {"port_id": "port1", "link_status": "up", "speed": "100", "duplex": "full", "poe_status": null},
    {"port_id": "port3", "link_status": "down", "speed": null, "duplex": null, "poe_status": null}
  ],
  "raw_output": "== [ port1 ]\nname: port1    egress-drop-mode: enabled    link-status: up (100Mbps full-duplex)   status: up    \n..."
}
```

**Response Fields:**
- `entries` (array): Best-effort parsed rows, one per port. Any field the parser didn't find on a given port is `null` — note `poe_status` is currently always `null`, since this command's output doesn't include a PoE field at all (confirmed on real hardware); a separate command would be needed for that.
- `raw_output` (string): The unparsed command output, always included.

**Errors:**

- `404 NOT FOUND` - Switch not found
- `400 BAD REQUEST` - Vendor not yet supported (FortiSwitch only, for now)
- `503 SERVICE UNAVAILABLE` - Switch stayed busy for 90s while this request waited its turn (`Retry-After` is set)
- `500 INTERNAL SERVER ERROR` - Connection failed, or the switch rejected the underlying command (same rejection-marker detection as mac-table)

**Supported vendors:** FortiSwitch only (`get switch physical-port`). Added for a live hardware incident where a MAC-table entry was missing on one port with no other way to tell "switch sees no link" from "device isn't sending traffic". Aruba/Cisco not yet implemented.

**✅ Verification status:** confirmed against real hardware (IT-02876-sw1, S124FF firmware, via provision@'s integration testing) — link-status/speed/duplex parse correctly. `poe_status` is not present in this command's output at all (confirmed), not just unparsed.

**Example:**

```bash
# Check whether a port that should have a device on it actually has link
curl -s http://localhost:4002/switches/it-02876-sw1/port-status | jq '.entries[] | select(.port_id == "port1")'
```


### PoE State

Per-port PoE facts for a PoE-capable switch, taken from the same cached port status (so it never waits for the switch). Raw values only: the service draws no conclusions (no "healthy" or "rebooting" fields).

**Endpoints:** `GET /switches/{id}/poe` (every PoE port) and `GET /switches/{id}/poe/{port_id}` (`3` and `port3` both work)

```json
{
  "switch_id": "it-02876-sw1",
  "ports": [
    {"port_id": "port1", "link_status": "up", "poe_admin": "enabled", "poe_status": "delivering",
     "last_operation": {"action": "reset", "status": "completed", "at": "2026-11-24T13:40:00Z"}}
  ]
}
```

- `poe_admin`: the PoE setting (`enabled` / `disabled`). `poe_status`: what the port does with it (`searching`, `delivering`, `fault`, `disabled`, ...). `poe_class`: IEEE class 0-4 of the detected device (only meaningful while one is detected). `poe_counters`: the switch's own `mps_absent`, `invalid_signature`, `power_denied`, `overload` and `short` counts since it started. All of these come from SNMP and are `null` when the switch is read over the console.
- **Lag:** on a FortiSwitch the SNMP agent shows a PoE change up to ~30 s after the switch applied it (`docs/learnings/snmp-fortiswitch.md`), which is why `poe_admin_from` exists.
- `unit` (top level of `GET /switches/{id}/poe`): the switch-wide totals `budget_watts`, `consumption_watts`, `threshold_percent` and `status` (`on` / `off` / `faulty`) from the standard main-PSE table; `null` until the first SNMP read.
- `poe_admin_from`: `last_operation` when `poe_admin` is the setting a `poe-on` / `poe-off` / `poe-reset` confirmed in the last minute instead of what the (lagging) SNMP agent reports; `null` otherwise.
- `last_operation`: the latest `poe-on` / `poe-off` / `poe-reset` on that port since the service started, or `null`. `status` is `in-progress`, `completed` or `failed` (`detail` holds the reason). It is kept in memory only.
- The response has the cache headers of the port-status lookup (`Age`, `Cache-Control`, `x-data-source`) but no `ETag`, because `last_operation` changes without a new snapshot.
- Errors: `404` unknown switch or a port without PoE, `400` a model without PoE or a vendor whose port status is not supported yet.

---

### Reload Configuration (Global)

Reload configuration from YAML files on disk and apply to **all** switches.

**⚡ This endpoint is always asynchronous** - it returns immediately with `202 Accepted` and processes configuration in the background. Poll `/api/status` to monitor progress.

**Config flow:**
```
YAML files (disk) --reload--> Memory --apply--> All switches (hardware)
```

**What it does:**
1. Re-reads all YAML configuration files from disk
2. Merges configs (if using multi-config mode)
3. Validates merged configuration
4. Updates in-memory config
5. Returns `202 Accepted` immediately
6. In background: Spawns parallel tasks to apply configuration to all switches

**When to use:**
- After manually editing YAML files (if file watcher is disabled)
- To force a full reload and re-apply to all switches
- After recovering from a config validation error

**See also:** `POST /switches/{id}/apply` to apply to just one switch without reloading.

**Note:** The file watcher automatically performs this operation when YAML files change on disk.

**Endpoint:** `POST /config/reload`

**Response:** `202 ACCEPTED`

```json
{
  "status": "accepted",
  "message": "Configuration reload started for 2 switch(es)",
  "switches_configuring": ["switch-01", "switch-02"],
  "switches_skipped": []
}
```

**Response Fields:**
- `switches_configuring`: Array of switch IDs whose apply is queued; a busy switch is [applied when it is free](#per-switch-operation-queue)
- `switches_skipped`: normally empty. Only a switch removed (`DELETE`) while this request was being handled; a switch that fails validation is in neither list (see `validation_failures` in `/api/status`)

**Monitoring Progress:**

Poll `/api/status` to check progress:
- `currently_configuring`: Array of switch IDs currently being configured (empty when idle)
- `pending_config_reload`: Array of switch IDs still waiting for their turn
- `switches[].last_result`: Shows the outcome after completion

```bash
# Poll status
curl http://localhost:4002/api/status | jq '{currently_configuring, pending_config_reload, switches: [.switches[] | {id, last_result}]}'
```

**Error Responses:**

- `500 INTERNAL SERVER ERROR` - Configuration file error or missing config paths

```json
{
  "error": "Switch ID 'orphan-switch' (from orphan.yaml) missing required fields: hostname, model. Hint: Check if switch ID matches between main config and folder configs."
}
```

```json
{
  "error": "Configuration paths not set - use --config-file to specify configuration"
}
```

**Example:**

```bash
# Reload and apply to all switches (async)
curl -X POST http://localhost:4002/config/reload

# Poll for completion
while true; do
  STATUS=$(curl -s http://localhost:4002/api/status)
  CONFIGURING=$(echo "$STATUS" | jq -r '.currently_configuring + .pending_config_reload | length')
  if [ "$CONFIGURING" = "0" ]; then
    echo "Done! All switches configured."
    echo "$STATUS" | jq '.switches[] | {id, last_result}'
    break
  fi
  echo "Still configuring $CONFIGURING switch(es)..."
  sleep 2
done
```

---

### Get Desired Configuration

Get the in-memory desired configuration for a specific switch. This returns the configuration stored in memory (loaded from YAML), NOT the actual running configuration from the switch hardware.

**Endpoint:** `GET /switches/{id}/desired-config`

**Path Parameters:**
- `id` (string, required): Switch ID

**Response:** `200 OK`

```json
{
  "id": "aruba-office-01",
  "hostname": "aruba-switch-01",
  "model": "Aruba2930F",
  "management_ip": "192.168.1.10",
  "vlans": [
    {"id": 10, "name": "management"},
    {"id": 100, "name": "users"}
  ],
  "ports": [
    {"port_id": "1", "mode": "access", "vlan": 100, "enabled": true}
  ],
  "port_mirrors": [],
  "snmp": null
}
```

**Error Response:** `404 NOT FOUND`

```json
{
  "error": "Switch 'unknown-id' not found"
}
```

**Example:**

```bash
curl http://localhost:4002/switches/aruba-office-01/desired-config | jq
```

---

### Set Switch Configuration (Create/Replace)

Create a new switch configuration or completely replace an existing one in memory.

**Endpoint:** `PUT /switches/{id}/desired-config`

**Path Parameters:**
- `id` (string, required): Switch ID - MUST match the `id` field in the request body

**Request Body:**

```json
{
  "id": "new-switch-01",
  "hostname": "new-switch",
  "model": "Aruba2930F",
  "management_ip": "192.168.1.100",
  "credentials": {
    "username": "admin",
    "password": "secret"
  },
  "vlans": [
    {"id": 10, "name": "management"}
  ],
  "ports": [
    {"port_id": "1", "mode": "access", "vlan": 10, "enabled": true}
  ]
}
```

**Required fields for NEW switches:**
- `id` - Switch identifier (must match URL)
- `hostname` - Switch hostname
- `model` - Switch model (e.g., `Aruba2930F`, `CiscoCatalyst9300_24P_UPOE`)
- `management_ip` - Management IP address
- `credentials` - Authentication credentials

**Response:**

- `201 CREATED` - New switch created
- `200 OK` - Existing switch replaced

```json
{
  "status": "ok",
  "message": "Switch 'new-switch-01' created",
  "switch_id": "new-switch-01"
}
```

**Error Responses:**

- `400 BAD REQUEST` - ID mismatch or missing required fields

```json
{
  "error": "ID mismatch: URL parameter 'sw-01' does not match request body id 'sw-02'"
}
```

```json
{
  "error": "New switch 'new-switch-01' requires fields: hostname, model, management_ip, credentials"
}
```

**Example:**

```bash
# Create a new switch
curl -X PUT http://localhost:4002/switches/new-switch-01/desired-config \
  -H "Content-Type: application/json" \
  -d '{
    "id": "new-switch-01",
    "hostname": "new-switch",
    "model": "Aruba2930F",
    "management_ip": "192.168.1.100",
    "credentials": {"username": "admin", "password": "secret"},
    "vlans": [{"id": 10, "name": "default"}]
  }'

# Replace existing switch config
curl -X PUT http://localhost:4002/switches/aruba-office-01/desired-config \
  -H "Content-Type: application/json" \
  -d @switch-config.json
```

---

### Patch Switch Configuration (Partial Update)

Update specific fields of an existing switch configuration. Merges changes into the existing config.

**Endpoint:** `PATCH /switches/{id}/desired-config`

**Path Parameters:**
- `id` (string, required): Switch ID - MUST match the `id` field in the request body

**Merge Behavior:**
- **Simple fields** (hostname, model, etc.): Replaced if provided
- **vlans**: Merged by VLAN `id` - add new, update existing
- **ports**: Merged by `port_id` - add new, update existing
- **port_mirrors**: Merged by `session_id` - add new, update existing
- **snmp**: Replaced entirely if provided

**Request Body:**

```json
{
  "id": "aruba-office-01",
  "vlans": [
    {"id": 200, "name": "new-vlan"}
  ],
  "ports": [
    {"port_id": "5", "mode": "access", "vlan": 200, "enabled": true}
  ]
}
```

**Response:** `200 OK`

```json
{
  "status": "ok",
  "message": "Switch 'aruba-office-01' config updated",
  "switch_id": "aruba-office-01"
}
```

**Error Responses:**

- `400 BAD REQUEST` - ID mismatch
- `404 NOT FOUND` - Switch doesn't exist (use PUT to create)

```json
{
  "error": "Switch 'unknown-id' not found. Use PUT to create new switches."
}
```

**Examples:**

```bash
# Add a new VLAN
curl -X PATCH http://localhost:4002/switches/aruba-office-01/desired-config \
  -H "Content-Type: application/json" \
  -d '{
    "id": "aruba-office-01",
    "vlans": [{"id": 300, "name": "guest-wifi"}]
  }'

# Update hostname
curl -X PATCH http://localhost:4002/switches/aruba-office-01/desired-config \
  -H "Content-Type: application/json" \
  -d '{"id": "aruba-office-01", "hostname": "new-hostname"}'

# Add port configuration
curl -X PATCH http://localhost:4002/switches/aruba-office-01/desired-config \
  -H "Content-Type: application/json" \
  -d '{
    "id": "aruba-office-01",
    "ports": [{"port_id": "10", "mode": "trunk", "vlan": 1, "allowed_vlans": [10, 20, 30]}]
  }'
```

---

### Delete Switch Configuration

Remove a switch from the in-memory configuration.

**Endpoint:** `DELETE /switches/{id}/desired-config`

**Path Parameters:**
- `id` (string, required): Switch ID

**Response:** `200 OK`

```json
{
  "status": "ok",
  "message": "Switch 'aruba-office-01' deleted"
}
```

**Error Response:** `404 NOT FOUND`

```json
{
  "error": "Switch 'unknown-id' not found"
}
```

**Example:**

```bash
curl -X DELETE http://localhost:4002/switches/old-switch-01/desired-config
```

**Note:** This only removes the switch from in-memory config. It does NOT:
- Modify the switch hardware
- Delete any YAML configuration files

#### Removed switches

What the service remembers about a switch that a `DELETE`, `POST /config/reload` or the file watcher takes out of the configuration:

- **Dropped:** cached mac-table, port status and PoE unit totals, the kept console session (one in use is closed when its operation ends), the `/api/status` entry and the PoE `last_operation`s. An operation still running writes none of it back. It finishes, and stays in `currently_configuring` until then.
- **Cancelled:** everything still waiting for the switch's turn fails at once with `switch removed from config`, and stays failed if the switch is added again. `mac-table`, `port-status`, `config`, `preview-diff`, `poe` and `poe-power` requests answer `404`; `poe-on` / `poe-off` / `poe-reset` send a `failed` event; a PoE batch reports the ports of its not-yet-started chunks as failed; an accepted apply is listed in `recent_errors`; a waiting file-watcher or reload apply is logged.
- **Kept:** the [link-trap counts](#snmp-traps-link-changes), also in the state file. `/metrics` leaves them out until the switch is configured again, then they continue.
- **Listed but failing validation** (see `validation_failures` in `/api/status`) is not removed: nothing waiting is cancelled, and the status entry and `last_operation`s are kept too. The rest is dropped as above.

---

## Error Handling

All endpoints return appropriate HTTP status codes:

- `200 OK` - Request successful
- `404 NOT FOUND` - Resource not found (switch not in configurat**Data source (`?source=`):** `console` is what `auto` uses for the MAC table, because only the console knows which VLAN a MAC is on. `?source=snmp` (needs `snmp.reads`) answers in about a second instead of ten, with the same MACs and ports but `vlan_id: null`; those answers are not cached, so they never reach callers that need the VLAN. Live answers carry an `x-data-source` header.

ion)
- `500 INTERNAL SERVER ERROR` - Server error (connection failure, configuration error, etc.)

Error responses include a JSON body with an `error` field describing the issue:

```json
{
  "error": "Detailed error message"
}
```

---

## Common Use Cases

### Check Service Health

```bash
# Quick health check
curl http://localhost:4002/health

# Detailed status with recent operations
curl http://localhost:4002/api/status | jq
```

### List All Switches

```bash
# Get all switches
curl http://localhost:4002/switches | jq

# Extract just switch IDs
curl http://localhost:4002/switches | jq -r '.switches[].id'

# Extract just hostnames
curl http://localhost:4002/switches | jq -r '.switches[].hostname'

# Find switches by model
curl http://localhost:4002/switches | jq '.switches[] | select(.model == "Aruba2930F")'
```

### Apply Configuration (Async)

```bash
# Apply to single switch (returns 202 immediately)
curl -X POST http://localhost:4002/switches/aruba-office-01/apply

# Apply and wait for completion
apply_and_wait() {
  local switch_id=$1

  # Start apply
  RESPONSE=$(curl -s -w "%{http_code}" -X POST "http://localhost:4002/switches/$switch_id/apply")
  HTTP_CODE="${RESPONSE: -3}"

  if [ "$HTTP_CODE" = "409" ]; then
    echo "Another apply in progress, waiting..."
    sleep 5
    apply_and_wait "$switch_id"
    return
  fi

  if [ "$HTTP_CODE" != "202" ]; then
    echo "Failed to start apply: HTTP $HTTP_CODE"
    return 1
  fi

  # Poll for completion
  while true; do
    STATUS=$(curl -s http://localhost:4002/api/status)
    CONFIGURING=$(echo "$STATUS" | jq -r '.currently_configuring | length')
    if [ "$CONFIGURING" = "0" ]; then
      echo "Apply complete for $switch_id"
      echo "$STATUS" | jq ".switches[] | select(.id == \"$switch_id\") | .last_result"
      return 0
    fi
    sleep 2
  done
}

apply_and_wait "aruba-office-01"
```

### Backup Configurations

```bash
# Backup single switch by ID
curl -s http://localhost:4002/switches/aruba-office-01/config | \
  jq -r '.config' > backups/aruba-office-01-$(date +%Y%m%d).conf

# Backup all switches (using ID for filename)
mkdir -p backups
for switch_id in $(curl -s http://localhost:4002/switches | jq -r '.switches[].id'); do
  echo "Backing up $switch_id..."
  curl -s "http://localhost:4002/switches/$switch_id/config" | \
    jq -r '.config' > "backups/$switch_id-$(date +%Y%m%d).conf"
done
```

### Monitor for Changes

```bash
# Watch for configuration changes
watch -n 30 'curl -s http://localhost:4002/switches | jq'

# Monitor recent errors
watch -n 10 'curl -s http://localhost:4002/api/status | jq .recent_errors'
```

### Integration with CI/CD

```bash
#!/bin/bash
# Apply configuration and verify (async-aware)

SWITCH_ID=${SWITCH_ID:-"aruba-office-01"}
TIMEOUT=300  # 5 minutes max

# Start async apply
RESPONSE=$(curl -s -w "%{http_code}" -X POST "http://localhost:4002/switches/$SWITCH_ID/apply")
HTTP_CODE="${RESPONSE: -3}"

if [ "$HTTP_CODE" = "404" ]; then
  echo "ERROR: Switch not found: $SWITCH_ID"
  exit 1
fi

if [ "$HTTP_CODE" = "409" ]; then
  echo "ERROR: Another configuration is in progress"
  exit 1
fi

if [ "$HTTP_CODE" != "202" ]; then
  echo "ERROR: Unexpected response: HTTP $HTTP_CODE"
  exit 1
fi

echo "Apply started for $SWITCH_ID, polling for completion..."

# Poll for completion
ELAPSED=0
while [ $ELAPSED -lt $TIMEOUT ]; do
  STATUS=$(curl -s http://localhost:4002/api/status)
  CONFIGURING=$(echo "$STATUS" | jq -r '.currently_configuring | length')

  if [ "$CONFIGURING" = "0" ]; then
    # Check result
    RESULT=$(echo "$STATUS" | jq -r ".switches[] | select(.id == \"$SWITCH_ID\") | .last_result")
    if [ -n "$RESULT" ] && [ "$RESULT" != "null" ]; then
      echo "Configuration completed for $SWITCH_ID"
      echo "Result: $RESULT"
      exit 0
    fi
  fi

  sleep 5
  ELAPSED=$((ELAPSED + 5))
done

echo "ERROR: Timeout waiting for configuration to complete"
exit 1
```

---

## Rate Limiting

Currently, there is no rate limiting implemented. When deploying in production:

1. Use a reverse proxy (nginx, Caddy) with rate limiting
2. Implement authentication/authorization at the proxy level
3. Consider switch connection limits (serial connections are exclusive)

---

## Security Considerations

⚠️ **Important Security Notes:**

1. **No Built-in Authentication**: The API has no authentication. Deploy behind a reverse proxy with authentication if exposed to networks beyond localhost.

2. **Credentials in Memory**: Switch credentials are stored in memory during runtime. Ensure proper access controls on the host system.

3. **Serial Device Access**: When using serial connections, the service needs appropriate permissions (dialout group membership on Linux).

4. **SSH Host Key Verification**: Currently simplified (accepts all). Consider implementing proper host key verification for production use.

5. **Configuration File Permissions**: Ensure configuration files containing passwords have restrictive permissions (chmod 600).

---

## Future Enhancements

Planned API improvements:

- [ ] Authentication and authorization (API tokens, mTLS)
- [ ] WebSocket support for real-time status updates
- [ ] Bulk operations endpoint (apply to multiple switches)
- [ ] Configuration validation endpoint (dry-run mode)
- [ ] Scheduled configuration application
- [ ] Configuration diff preview endpoint
- [ ] Switch discovery endpoint
- [ ] Metrics endpoint (Prometheus format)
- [x] ~~Configuration API (PUT/PATCH/DELETE)~~ - Implemented!
