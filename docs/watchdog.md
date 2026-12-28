# Direct HTTP watchdog v2.1

The optional listener serves only `GET /healthz` in the long-running service.
It starts after local initialization. It does not open during checks, setup,
imports, diagnostics or single-run collection. Without `WATCHDOG_CONFIG`,
the listener stays disabled. A configured file that cannot be loaded or a
port that cannot be bound fails service startup. There is no fallback.

## Set up tapo-telemetry

Use `deploy/watchdog.example.json` as a template.

```json
{
  "bind_ip": "192.0.2.10",
  "port": 19441,
  "allowed_cidrs": [
    "192.0.2.35/32"
  ],
  "warning_after": 3,
  "auth_unhealthy_after": 2
}
```

Replace the documentation addresses and example port before use.

- `bind_ip` must be a specific local IPv4 or IPv6 address. Choose the
  internal interface reachable from Infra Manager. Wildcards are refused.
- `port` is an integer from 1024 through 65535. Assign a distinct free
  port to each service on that address.
- `allowed_cidrs` is a nonempty list of network prefixes using the same
  IP family. Use network addresses with zero host bits. A single monitor
  can use /32 or /128. A /0 prefix is refused. Only the TCP peer counts.
  Forwarding headers cannot grant access.
- Optional `hostname` sets the expected DNS name for the Host header.
  Omit it to use the configured address. Include the port in the probe
  URL and bracket literal IPv6 addresses. Example URL for this template
  is `http://192.0.2.10:19441/healthz`.

Restrict the port to the monitoring source at the firewall. This internal
HTTP endpoint is unauthenticated and provides no TLS identity verification.
Keep it off nginx and external networks. The application's other listeners,
access rules and credentials are unchanged. Never send cookies or secrets.

Save the edited JSON as `watchdog.json`. Use an absolute regular file,
at most 64 KiB, mode 0640 (legacy 0600 also accepted), readable by the service.
Keep live settings outside the checkout. With the service already installed,
run these commands on the deployment host.

```sh
sudo install -o root -g tapoagent -m 0640 watchdog.json /etc/tapo-telemetry/watchdog.json
sudo systemctl edit tapo-telemetry.service
```

Add these lines to a systemd drop-in.

```ini
[Service]
Environment=WATCHDOG_CONFIG=/etc/tapo-telemetry/watchdog.json
```

Restart with `sudo systemctl restart tapo-telemetry.service`. Restart again
after configuration changes. To disable, remove just the WATCHDOG_CONFIG
setting from the override, reload systemd and restart the service.

## Warning and recovery behavior

Use a warning-aware Infra Manager worker and the **Watchdog API** probe
before upgrading. Older workers can treat a warning body as a failed probe.
Existing watchdog configurations use the defaults. Both optional settings
accept integers from 2 through 1000.

| Condition | Response |
| --- | --- |
| Healthy or below the ordinary failure threshold | Empty HTTP 200 |
| `warning_after` consecutive failures of one operation (default 3) | HTTP 200 with JSON warning |
| First explicit service authentication failure or access denial | HTTP 200 with JSON warning |
| `auth_unhealthy_after` consecutive auth failures of that operation (default 2) | Empty HTTP 503 |

Ordinary failures alone stay at warning severity. A different failure breaks
the consecutive auth count before escalation. A successful result for the
affected operation clears its state. A 503 takes priority until that operation
succeeds. Counters are in memory and reset on restart. Startup failures can
prevent the listener from opening. A probe reads the latest results without
contacting dependencies or advancing the counters. A quiet worker with no
new results retains its last state.

Every response sets `Cache-Control: no-store`. A warning has content type
`application/json` and a fixed public message. Private details stay out of
the response. Infra Manager controls alerts and recovery actions.

Hub polling, each sensor's live and history reads, and database replay have
separate counters. Skipped sensors and empty replay passes do not count.
After a hub login rejection, the monitored collector waits at least five
minutes and at least one live poll interval before retrying. At the auth
threshold it pauses hub requests until restart while continuing spool replay.
Correct the credentials before restarting. Without watchdog or with a single
run, a hub authentication rejection continues to exit with status 78.

## Verify from the monitor

Set `HEALTH_URL` to the actual direct HTTP URL including the port and
`/healthz`. Use the Infra Manager Watchdog API preset without a proxy,
authentication or redirects.

```sh
curl -q --silent --show-error --noproxy '*' --proto '=http' \
  --connect-timeout 3 --max-time 8 --dump-header - \
  --write-out '\n%{http_code} %{size_download}\n' \
  "${HEALTH_URL:?Set HEALTH_URL to the direct HTTP URL}"
```

A healthy probe prints `200 0` below the headers. A warning prints its JSON
body and a nonzero byte count. Check the peer network for 403, authority for
421, exact path for 404 and method for 405. Send a GET without a query or
request body. Check the service journal for details before retrying credentials.
