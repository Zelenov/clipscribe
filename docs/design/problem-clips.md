# Problem clips

Users run clipscribe on their own footage with their own API key, so it gets clips nobody
checked first. Each case below either gets a correct description or fails with an error that
says what is wrong.

| Clip | What happens | Where |
|---|---|---|
| Damaged, cut off | The frames that still decode are described. If none decode, the error is `Error::Unreadable` with GStreamer's reason. | `frames::Clip::sample` stops at the first frame it cannot read once it has some frames. |
| Empty file, no video stream | `Error::Unreadable`. | `frames::Clip::open` |
| Blank picture (all black or one flat colour) | `Error::Blank`, before any request, so nothing is billed. With subtitles the clip is still described, because something is said in it. A moment (`describe_moment`) is never blank: a fade to black is a fine thing to mark. | `frames::all_blank` (luma standard deviation < 4 in every frame), checked in `folder.rs`'s `read_frames` |
| Famous person | Described without a name: every prompt says "Do not guess who people are". | prompts |
| Film or TV clip | Described like any footage. | no special handling |
| Sexual content | The model sets the answer's required `explicit` field and leaves the description empty. The result is `Error::Declined { why: Declined::Sexual }`. | `EXPLICIT_INSTRUCTION`, `answer_declined` |
| Anything else the model or a safety classifier refuses | Anthropic sends HTTP 200 with `stop_reason: "refusal"` (often with no content). OpenAI sends a `refusal` field or `finish_reason: "content_filter"`. Gemini sends `promptFeedback.blockReason` or a `SAFETY`-type `finishReason`. All become `Declined::Refused`. | `answer_declined` |
| Provider blocks the request outright | Anthropic: 400 "Output blocked by content filtering policy". OpenAI: 400 `content_policy_violation` ("not allowed by our safety system"). Gemini: a 400 naming its content policy. All become `AiError::Declined`, then `Declined::Blocked`. These are not retried. | `provider::is_policy_block` |

Why a schema field as well as the stop reason: with structured outputs the model may write a
valid answer whose summary is a polite refusal, or a toned-down description of explicit footage.
If the decline is a field the model fills in, the caller learns why, every time, and the same
way on every provider.

Strict, per the owner (2026-11-29): all sexual content is declined, legal adult content
included. clipscribe does not describe it, and it does not describe and then flag it (a
`Description::explicit` field the caller acts on). The permissive option was rejected because
the provider's usage policy makes those descriptions unpredictable: sometimes toned down,
sometimes refused.

Not done: server-side refusal fallbacks (`fallbacks`). They would re-run a declined clip on
another model, which is the opposite of what is wanted here.

Tests: the decline paths are tested against canned API responses (`anthropic.rs`, `openai.rs`,
`lib.rs`) and through a folder run with a fake provider (`folder.rs`) and the prompt and schema against the exact text. Blank and damaged files are tested
on the CI clips and on generated frames. The repository holds no explicit footage, so the real
model's `explicit` judgement is not tested automatically. The live test only checks that a
normal clip is still described.

A declined clip fails alone: a folder run goes on to the next clip, and its billed usage is
counted (`Error::billed`). A blank clip is never sent, so it costs nothing.
