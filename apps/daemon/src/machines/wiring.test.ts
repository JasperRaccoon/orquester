import assert from "node:assert/strict";
import test from "node:test";

import { BOX_NICS_EVENT } from "@orquester/api";

import { localBoxConnection } from "../boxes/testing.ts";
import type { DaemonBoxes } from "../boxes/wiring.ts";
import { createDaemonMachines } from "./wiring.ts";

test("a box's NIC reports are listened to only while it is connected: a destroyed box leaves no listener behind", async () => {
  const connection = localBoxConnection({ boxId: "box-1" });
  let listening = 0;
  const onEvent = connection.onEvent.bind(connection);
  connection.onEvent = (name, listener) => {
    assert.equal(name, BOX_NICS_EVENT);
    listening += 1;
    const off = onEvent(name, listener);
    return () => {
      listening -= 1;
      off();
    };
  };
  const links = new Set<(boxId: string, connected: boolean) => void>();
  const boxes = {
    service: { registry: { list: () => [], summary: () => undefined, onChange: () => () => undefined }, byo: {}, setMachineAccess: () => undefined },
    hub: {
      get: () => connection,
      onConnectionChange: (listener: (boxId: string, connected: boolean) => void) => {
        links.add(listener);
        return () => links.delete(listener);
      }
    },
    machineSshAccess: null
  } as unknown as DaemonBoxes;
  const machines = createDaemonMachines({ baseDir: "/nonexistent", boxes, broadcaster: { publish: () => undefined }, localTailscale: null });
  const link = (connected: boolean): void => {
    for (const listener of links) listener("box-1", connected);
  };

  link(true);
  link(true);
  assert.equal(listening, 1);
  link(false);
  assert.equal(listening, 0);
  link(true);
  assert.equal(listening, 1);
  await machines.stop();
  assert.equal(listening, 0);
});
