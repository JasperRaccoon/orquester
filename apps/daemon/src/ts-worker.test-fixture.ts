// A worker module for `ts-worker.test.ts`: a parameter property is TypeScript that Node's own type
// stripping refuses, so only a registered tsx loads it.
import { parentPort } from "node:worker_threads";

class Answer {
  constructor(private readonly value: number) {}
  text(): string {
    return `loaded ${this.value}`;
  }
}

parentPort?.postMessage(new Answer(42).text());
