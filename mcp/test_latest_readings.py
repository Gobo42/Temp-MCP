#!/usr/bin/env python3
"""Verify current-reading queries use bounded lookup work on the isolated fixture."""
import json
import os
from pathlib import Path
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOCKET = "/build/tmp/mariadb-mcp-fixture/test.sock"
CLIENT = "/build/tmp/mariadb-mcp/server/usr/bin/mariadb"


def sql(statement):
    environment = dict(os.environ, LD_LIBRARY_PATH="/build/tmp/mariadb-mcp/server/usr/lib/x86_64-linux-gnu")
    result = subprocess.run([CLIENT, "--no-defaults", "--socket=" + SOCKET, "-u", "root", "--batch", "--skip-column-names", "--raw", "mcp_tapo_fixture"], input=statement, text=True, capture_output=True, env=environment, timeout=20)
    if result.returncode:
        raise AssertionError(result.stderr)
    return result.stdout


def tables(node):
    if isinstance(node, dict):
        if "table_name" in node:
            yield node
        for value in node.values():
            yield from tables(value)
    elif isinstance(node, list):
        for value in node:
            yield from tables(value)


class LatestReadingTests(unittest.TestCase):
    def test_current_queries_do_not_scan_accumulated_history(self):
        self.assertTrue(Path(SOCKET).is_socket(), "start the isolated MariaDB fixture")
        sql("INSERT INTO measurements(measurement_key,sensor_id,collected_at,temperature_c,humidity_pct,source,batch_id) SELECT CONCAT('scale-',seq), ELT(1+MOD(seq,3),'a','d','f'), UTC_TIMESTAMP(3)-INTERVAL 1 DAY-INTERVAL seq SECOND,20,50,'live','scale' FROM seq_1_to_40000;")
        try:
            app = json.loads((ROOT / "mcp/apps.d/tapo.json").read_text())
            for tool in app["tools"]:
                if tool["name"] == "get_sensor_history":
                    continue
                with self.subTest(tool=tool["name"]):
                    query = tool["sql"]
                    for binding in tool["bindings"]:
                        value = {"now_utc":"UTC_TIMESTAMP(6)", "stale_seconds":"180", "sensor_id":"NULL", "fetch_limit":"501"}[binding["name"]]
                        query = query.replace("?", value, 1)
                    plan = json.loads(sql("SET STATEMENT max_statement_time=5 FOR ANALYZE FORMAT=JSON " + query))
                    for table in tables(plan):
                        self.assertLessEqual(table.get("r_rows", 0), 20, "latest-read lookup scans history: " + str(table.get("table_name")))
        finally:
            sql("DELETE FROM measurements WHERE batch_id='scale';")


if __name__ == "__main__":
    unittest.main()
