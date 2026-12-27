# Not ported

No test is left out. Two carry less than in TS, because a `serde_json::Value` cannot hold the value they use:

- `expressions.test.ts` "does not traverse non-plain objects": the `Date` and class-instance cases. Only the plain-object case remains (`traverses_plain_objects`).
- `expressions.test.ts` "a cyclic value warns rather than throwing": a value nested past the JSON writer's depth limit stands in for the cycle (`an_unserializable_value_warns`).
