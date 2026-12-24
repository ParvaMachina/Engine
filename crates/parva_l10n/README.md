# parva_l10n

Localization: Fluent messages, locale fallback, locale-aware number formatting and case mapping.

- **Layer:** none (outside layers 0 to 3, closed to the simulation)
- **Workspace dependencies:** `parva_det`

## What is in it

- `Localization`: Fluent bundles (one per locale, built on `fluent-bundle` directly) behind one lookup.
  The fallback chain is the requested locale, its parents (`tr-TR` then `tr`), then the base locale.
  `format`, `format_attr` and `format_markup` never fail: a message nobody has shows its key (or `⟦key⟧` in
  development mode) and is listed once by `missing()`. Sources are added per locale and content layer with
  `add_source(locale, layer, path, text)`; later layers override earlier ones, and the crate reads no files.
- No translation source makes Fluent overflow or panic: what would (too deep a nesting, a `\u` escape cut
  short, a number with more than 18 decimals) is reported and left out, `{{ x }}` and a select on a literal are
  handed to Fluent in an equivalent spelling, and a message past 100 placeables shows as a missing one does
  (`over_limit()` lists those that do so when formatted without parameters; its work is in proportion to the
  sources, and it says what it could not check).
- What one formatting can ask for is held to about 50 MB. Fluent holds the arguments of a call together and
  does not count them against its ceiling, so an entry holds at most 16 KiB (`MAX_ENTRY_BYTES`), a call at most
  32 arguments, those of the calls inside it included (`MAX_CALL_ARGUMENTS`), and the value of a named argument
  is a string or a number. An entry that breaks one of these is reported and left out.
- `Arg`: the parameters a message takes: `Int`, `Fx` (exact, no float on the way to the digits), `Text`,
  `Key` (a nested localized name, depth limit 4) and `Date` (spelled out by `calendar-month-<n>` and
  `date-long` messages; ICU date formatting is not used).
- Numbers go through `icu_decimal`, so `1.234,5` in Turkish and `1,234.5` in English; plural selection works for
  `Int` and `Fx`; `NUMBER()` honours `minimumIntegerDigits`, `minimum/maximumFractionDigits` and `useGrouping`
  (percent and currency styles are not supported).
- `casing` (also on `Localization`): `upper`, `lower` and `capitalize_first` through `icu_casemap`, with the
  Turkish `i`/`İ` and `ı`/`I` rules.
- `markup`: the rich-text tag language (`[b]`, `[i]`, `[c=token]`, `[icon=name]`, `[link=target]`), its parser,
  and `escape`. `format_markup` escapes every text parameter so only a translator's tags are live.
- `message_id(key)`: the Fluent name of a content text key, the dots turned into hyphens
  (`event.harvest_failure.title` is the message `event-harvest_failure-title`). Every lookup and `check`
  apply it; a hyphenated id is unchanged.
- `check(base, other, used_keys)`: missing and unreachable messages and attributes, content keys the base locale
  lacks, and every FTL syntax and markup error with `path:line:col`.

The simulation produces message keys and parameters only. This crate renders them, so no layer 0 to 3 crate may depend on it; `cargo xtask check-layers` rejects the dependency. Floating point is legitimate here and the crate carries its own `clippy.toml`; hash-ordered collections stay banned. A `Localization` belongs to one thread.

## Working on it

```bash
cargo test -p parva_l10n
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_l10n --open`.
