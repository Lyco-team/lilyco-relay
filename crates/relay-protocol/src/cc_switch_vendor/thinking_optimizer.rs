// CC Switch e716d8d831e4abe776574b09ad1fe927aa62c2d3; MIT, Copyright (c) 2025 Jason Young.
// See third_party/cc-switch/LICENSE. Adapted for Relay; no desktop runtime.
pub(crate) fn uses_adaptive_thinking(model: &str) -> bool {
    let normalized = normalize_model_name(model);
    [
        "fable-5",
        "mythos-5",
        "mythos-preview",
        "sonnet-5",
        "opus-5",
        "opus-4-8",
        "opus-4-7",
        "opus-4-6",
        "sonnet-4-6",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

/// Models where omitting `thinking` still leaves adaptive thinking enabled
/// (Claude thinking docs, per-model table: the 5.x Fable / Mythos / Opus /
/// Sonnet generations and Mythos Preview; Opus 4.x and Sonnet 4.x are off).
pub(crate) fn adaptive_thinking_is_default(model: &str) -> bool {
    let normalized = normalize_model_name(model);
    [
        "fable-5",
        "mythos-5",
        "mythos-preview",
        "opus-5",
        "sonnet-5",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

/// Models that reject `thinking: {"type":"disabled"}` at every effort level
/// (Fable / Mythos 5.x, Opus 5.5 and Sonnet 5.5).
pub(crate) fn thinking_cannot_be_disabled(model: &str) -> bool {
    let normalized = normalize_model_name(model);
    ["fable-5", "mythos-5", "opus-5-5", "sonnet-5-5"]
        .iter()
        .any(|needle| normalized.contains(needle))
}

/// Adaptive-only models that accept a replayed tool turn without a thinking
/// block (adaptive thinking may skip thinking before a tool call), so unsigned
/// tool history keeps adaptive thinking instead of having to disable it.
/// Fable 5.2 verified against a real Messages upstream (#10070); earlier
/// Fable / Mythos generations stay on the local rejection until verified.
pub(crate) fn accepts_unsigned_tool_history(model: &str) -> bool {
    let normalized = normalize_model_name(model);
    ["opus-5-5", "sonnet-5-5"]
        .iter()
        .any(|needle| normalized.contains(needle))
        // `fable-5-2` is also a prefix of dated Fable 5 snapshots such as
        // `fable-5-20260609`, so require a non-digit after the minor version.
        || normalized.match_indices("fable-5-2").any(|(at, needle)| {
            !normalized[at + needle.len()..]
                .starts_with(|c: char| c.is_ascii_digit())
        })
}

fn normalize_model_name(model: &str) -> String {
    model.trim().to_ascii_lowercase().replace(['.', '_'], "-")
}
