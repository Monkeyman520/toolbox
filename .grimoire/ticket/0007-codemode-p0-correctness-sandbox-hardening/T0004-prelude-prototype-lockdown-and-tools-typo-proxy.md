# Built-In Prototype Lockdown (Override-Safe) & Reusable `tools` Typo-Suggestion `Proxy`

**Ticket ID:** T0004
**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C10`, `REQ-C11`; refines [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) `REQ-S02`)
**Status:** Done

## Goal

Harden the QuickJS sandbox prelude in `sandbox.rs` to Pi `prelude-source.ts` parity so that:
- Host-bridge internal references are captured before user code executes and cannot be tampered with;
- `globalThis`, built-in constructors/prototypes, and intrinsic iterator prototypes are recursively frozen while avoiding the JavaScript override mistake on common subclass-assigned properties;
- `tools` (via a reusable helper ready for future namespace objects) is wrapped in a `Proxy` that provides fuzzy typo suggestions on missing properties while transparently passing through `in`, `then`, `toJSON`, and `Symbol` lookups.

## Affected Surfaces

- `crates/codemode-cli/src/sandbox.rs` (JS bootstrap prelude inside `install_host_bridge` and targeted unit tests for lockdown, override-mistake subclassing, and `tools` Proxy behavior)

## Approach

- **Intrinsic closure capture:**
  - At the start of the prelude IIFE (before exposing globals or running user code), capture private references to `JSON.stringify`, `JSON.parse`, `Promise.prototype.then`, `Error`, `TypeError`, `Object.freeze`, `Object.defineProperty`, `Object.getOwnPropertyDescriptor`, `Object.getOwnPropertyNames`, `Object.getOwnPropertySymbols`, `Object.getPrototypeOf`, `Reflect`, `Proxy`, `Array.prototype.map`, `Array.prototype.join`, etc., and use those captured helpers inside `unwrap`, `formatValue`, `tools.*`, `text`, `image`, and `console.*`.
- **Recursive lockdown with override-mistake mitigation:**
  - Before freezing prototypes, convert data properties named `constructor`, `name`, `message`, `toString`, `valueOf`, and `toJSON` on built-in prototypes to override-safe getter/setter accessors (matching Pi `prelude-source.ts` / SES `enablePropertyOverrides` pattern):
    - Reading returns the original value on the prototype.
    - Writing on the prototype itself throws `TypeError` (preserving immutability of the prototype).
    - Writing on an inheriting receiver (`receiver !== proto`, e.g., `this.name = "MyErr"` inside `class MyErr extends Error`) defines an own writable/enumerable/configurable data property on `receiver`.
  - Collect intrinsic roots to recursively freeze (with cycle-tracking `Set`): `globalThis`, all reachable built-in constructors & `.prototype` objects (`Object`, `Function`, `Array`, `String`, `Number`, `Boolean`, `Symbol`, `BigInt`, `Promise`, `Error` and all error subclasses, `Map`, `Set`, `WeakMap`, `WeakSet`, `RegExp`, `Date`, `JSON`, `Math`, `Reflect`, `Proxy`, `ArrayBuffer`, `DataView`, `TypedArray` base + subclasses), plus hidden intrinsic prototypes reached via `Object.getPrototypeOf`:
    - `ArrayIteratorPrototype` (`Object.getPrototypeOf([][Symbol.iterator]())`)
    - `StringIteratorPrototype`, `MapIteratorPrototype`, `SetIteratorPrototype`
    - `GeneratorFunction` / `GeneratorPrototype`, `AsyncFunction`, `AsyncGeneratorFunction` / `AsyncGeneratorPrototype`
    - `IteratorPrototype` (base of iterator prototypes).
- **Reusable fuzzy typo-suggestion `Proxy`:**
  - Implement `createNamespaceProxy(target, namespaceName)` wrapping `Object.freeze(target)` in a `Proxy`:
    - `has(t, prop)` passes through (`prop in t`).
    - `get(t, prop, receiver)`:
      - If `typeof prop === "symbol"` or `prop === "then"` or `prop === "toJSON"` or `Object.prototype.hasOwnProperty.call(t, prop)`: return `Reflect.get(t, prop, receiver)`.
      - Otherwise compute normalized fuzzy match (lowercasing + stripping separators `_`/`-`, checking prefix/substring and Levenshtein edit distance against `Object.keys(t)`) and throw `new TypeError(\`${namespaceName}.${prop} does not exist. Did you mean ${namespaceName}.${best}?\`)` (or `new TypeError(\`${namespaceName}.${prop} does not exist.\`)` when no candidate is close).
  - Apply `createNamespaceProxy(..., "tools")` to `globalThis.tools`.

## Dependencies and Coordination

- **Blocked by:** `T0003` (builds on `T0003`'s `ExecutionResult` error assertions and updated `install_host_bridge` prelude).
- **Blocks:** `T0005` (full P0 E2E verification includes lockdown & `tools` Proxy scenarios).
- **Coordination risks:** Scoped strictly to the JS prelude and unit tests in `crates/codemode-cli/src/sandbox.rs`; keep Rust execution loop changes untouched.

## Acceptance

- [ ] Attempting `Array.prototype.toJSON = () => "bad"`, `Object.prototype.toJSON = () => "bad"`, `JSON.stringify = () => "bad"`, `globalThis.injected = 1`, or mutating an iterator prototype (e.g., `Object.getPrototypeOf([][Symbol.iterator]()).next = () => {}`) fails with `TypeError` (`ok: false`, `error.kind == "script"`, `error.name == "TypeError"`).
- [ ] Subclassing built-ins works without hitting the JS override mistake: `class MyErr extends Error { constructor(m: string) { super(m); this.name = "MyErr"; this.toString = () => "custom"; } }` executes and assigns `this.name` / `this.toString` cleanly.
- [ ] Host bridge calls (`tools.read`, `text`, `return { a: 1 }`) remain unaffected even if user objects define custom own `toJSON` or shadow local variables.
- [ ] Accessing `tools.readFile` throws `TypeError` containing `tools.readFile does not exist. Did you mean tools.read?` (and similarly for `tools.writeFile` → `tools.write`, `tools.runBash` → `tools.bash`, `tools.editFile` → `tools.edit`).
- [ ] Accessing a completely unrelated property (e.g., `tools.zzzzzz`) throws `TypeError: tools.zzzzzz does not exist.` without a nonsensical suggestion.
- [ ] `"read" in tools === true`, `"readFile" in tools === false`, `Promise.resolve(tools)` resolves cleanly (`then` passthrough), and `JSON.stringify(tools)` does not throw (`toJSON` passthrough).
- [ ] `cargo test -p codemode-cli` and `cargo clippy -p codemode-cli --all-targets` pass with zero warnings.

## Out of Scope

- P2 namespace tool implementations themselves (only the reusable `Proxy` factory is established here).
- OS-level process sandboxing or network namespaces.
