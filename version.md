# 0.23.0
## Added
- Library: `DescribeFile::apply_edits` applies an editor's marker edits (`describe_file::Edit::Set` / `Delete`) to a description file by the format's rules: ids kept, a moved part becomes a moment, the parts still cover the clip, everything sorted (#78, for frename#666).
- Library: `marker_title_and_description` gives a marker's title and its description, left out when it only repeats the title.

# 0.22.0
## Added
- `Description::shots_without_frame` counts the shots of a `--frames shots` edit the model did not see (over 60 shots); the text output adds `· N shots without a frame`, `--json` adds `shots_without_frame` when it is not 0 (#40).

## Changed
- `Description` has a new field, `shots_without_frame`: code that builds one needs it, or `..Description::default()` (frename: tests that build a `Description`). Clips cached by a folder run before this version report 0.

# 0.21.2
## Changed
- `FrameSampling::Shots` (`--frames shots`, experimental): a shot that looks the same as an
  earlier one (two cameras cut back and forth, a shot the edit returns to) shares that shot's
  frame when the budget is short: it keeps its own frame only when the budget has room after the
  other shots, and over 60 shots it is dropped first. The request tells the model which shots
  are framed like which. Frame count, budget and estimate are unchanged
  (#40). No API change.

# 0.21.1
## Changed
- `FrameSampling::Shots` (`--frames shots`, experimental) spends the frames left after one per
  shot on the longest and busiest shots: a shot whose picture keeps changing gets more (up to one
  a second), a still one fewer, so a held picture no longer takes frames a fast part needs. No
  clip gets fewer frames than before; an edit may get one or two more, used on its busy shots,
  up to the same budget. The estimate is unchanged (#40). No API change.

# 0.21.0
## Added
- Stories, markers and pauses (#63). In `MomentsMode::Important` (the default) the segments are
  the clip's stories: the shortest stretches that each tell a coherent story and could be posted
  on their own; they may overlap, and joined clips come back as one story each.
- `Description::markers` (`Marker { time_s, title, description }`): the beats of the stories, one
  per scene or subject or montage shot, on the frame that makes the best screenshot; at most 20
  (`MAX_MARKERS`).
- `Description::pauses` (`Pause { start_s, end_s }`): stretches with no speech and nothing new on
  screen, measured from the subtitles and the frames; `None` without subtitles or with
  `FrameSampling::Shots`.
- The text output lists markers under their story and a `Pauses:` line; `--json` has `markers`
  and `pauses` (`null` when not looked for); the description file has markers as point `moments`
  and a new `pauses` list.

## Changed
- `Description` has two new fields, `markers` and `pauses`, and implements `Default`: code that
  builds one needs them, or `..Description::default()` (frename: tests that build a
  `Description`). `DescribeFile` has a new field `pauses` (`None` keeps the old file).
- `important` mode no longer drops ranges that tile the clip, and its answer has `markers`
  instead of `distinct_parts`. A story that is the main range is dropped.
- Clips described in `important` mode before are described again once (`--resume` cache key
  `moments=stories`), since their answers have no markers. Clips cached in `full` mode keep their
  entry and have no pauses (`null`) until described again with `--force`.

# 0.20.0
## Added
- A clip the AI will not describe for what it shows fails with `Error::Declined { why, usage }`
  saying why (`Declined::Sexual`, `Refused` or `Blocked`); it is not retried, and a folder run
  goes on to the next clip. Sexual content is never described.
- A clip whose every frame is one flat colour and that has no subtitles fails with `Error::Blank`
  without being sent, so it costs nothing.
- `Error::billed()`: what a failed clip was still billed for.

## Changed
- Library: `Error` has new variants `Blank` and `Declined`, and `AiError` has `Blocked`; add arms
  where you match them exhaustively. frename: `ai_reason` (`AiError::Blocked`), `failure_reason`
  (`Blank`, `Declined`) and the batch result (`Blank`, and `Declined` recording its `usage` like
  `BadAnswer`).
- Every request with frames asks for a new required `explicit` answer field (`schema_for`,
  `combined_schema_for`, `moment_schema`); code that builds its own request should check
  `answer_declined(&response)` before parsing.
- Descriptions cached by an earlier version are still served from the cache; use `--force` (or
  `RunOptions::force`) to check them again.

# 0.19.1
## Fixed
- A file that is not a video now always fails with GStreamer's reason (for example "Could not
  determine type of stream."), not sometimes "no frame in time" when the machine is busy.

# 0.19.0
## Added
- `dump_clip_frames_with_subtitles`: `dump_clip_frames` for a clip with subtitles; `--estimate
  --dump-frames` uses the `.srt` unless `--no-subtitles`.

## Changed
- With subtitles, key frames and `FrameSampling::Shots` frames move to pauses, line starts and
  long lines' middles; the same number of frames, and nothing changes without subtitles.
- `frames.json` labels the frames the subtitles picked `pause`, `cue_start` or `long_cue`.

# 0.18.0
## Added
- The description file (`clip.describe.json`, docs/describe-format.md): `describe_file::DescribeFile`
  reads, writes and checks it, keeping fields it does not know; `save_run` writes it next to a
  described video, with the picture's size, frame rate and cuts read from the video, and merges
  with a file already there so what a person made or changed stays; `merge_run`,
  `render_mentions` and `new_id` follow the format's rules. `--describe-file` writes it from the
  command line. `frames::probe_frame` gives a video's shown size and frame rate.
- Every moment has a marker title (`Segment::title`: 1–5 words, at most 40 characters), shown in
  the text output and in `--json`; the model also says which language it wrote in
  (`Description::lang`). An answer without a title gets one made from its description.
- `SummaryLanguage::code` gives the language's ISO 639-1 code.

## Changed
- `Segment` has a new field `title` and `Description` a new field `lang`: code that builds them
  needs the fields (frename: tests that build a `Description`). Requests ask for both, a few
  output tokens more per moment, in every moments mode.
- The text output shows each moment as `0:10–0:14  Title: description` (was
  `0:10–0:14  description`).

# 0.17.0
## Added
- Google Gemini as a third provider: `Provider::Gemini`, the models `gemini-3.1-flash-lite` (the
  cheap one) and `gemini-3.5-flash` in `MODELS`, `--provider gemini` with `GEMINI_API_KEY`. Frames
  go as images at Gemini's low media resolution (280 tokens a frame, about as many as Claude's).
  A wrong key (Google answers 400, not 401) and used-up prepaid credit are told apart from a rate
  limit, like the other providers.

## Changed
- `Provider` has a new variant, `Gemini`: a `match` on it that has no `_` arm needs one more arm
  (frename: `ai::key::ApiKey::of_provider`).
- `estimate_usage` and `estimate_usage_sampled` count a frame the way its model's provider bills
  it (OpenAI: 255 tokens, was 209; Gemini 280), so `--estimate` for the OpenAI models rises about
  20 %.

# 0.16.2
## Changed
- `FrameSampling::Shots` (`--frames shots`, experimental): in a clip with more than one shot, each
  frame is sent with its shot (`shot 3 of 10, 3.6–9.7 s`) and the instructions say what it means,
  so a moment can start or end on a cut. A clip of one shot, and every other way of sampling,
  sends the request it always did.

# 0.16.1
## Fixed
- Shot detection on fast montages: a jump of 10 percent or more between two frames is a cut even
  when the cuts next to it are as strong (cuts 0.8 s apart used to hide each other, so half of
  them were lost). A slow camera move that speeds up is no longer taken for a dissolve, and a
  dissolve no longer runs over the cut that follows it. On a 16 s travel montage with 10 cuts,
  `--shots` now finds 9 cuts plus one under the half-second minimum (it found 4 before).

# 0.16.0
## Added
- Library: `Options::instructions` takes your own notes about the footage (names to use, things to
  mark as moments, tags to suggest), up to 2000 characters. They are added to the request of
  `describe`, `describe_with_tags`, `suggest_tags` and `describe_moment`, and cannot change the
  answer's format or language. A tag a note asks for that is not in the vocabulary comes back as
  a tag idea. `None` keeps every request exactly as it was. `add_instructions` adds notes to a
  request you build yourself; add the notes' length to `subtitle_bytes` of `estimate_usage`.
- Command line: `--instructions "<text>"` and `--instructions-file <path>`. Changing the notes
  describes cached videos again.

## Changed
- `Options` has a new field, `instructions`: set `instructions: None` where you build it (frename
  does exactly that, nothing else changes).
- `Error` has a new variant, `InstructionsTooLong { chars, max }`, returned before anything is
  sent when the notes are over the limit: a `match` on it without a wildcard arm must handle it.

# 0.15.0
## Added
- Library: `FrameSampling::Shots` takes one frame from the middle of every shot of an edited video
  instead of one per time window, so no shot of a montage goes unseen and none is wasted on a
  dissolve; the frame budget is at least the number of shots (up to 60) and the rest goes to the
  longest shots. It reads the clip once more to find the shots and is experimental: it is never
  the default, and look-alike shots still get a frame each. `frame_budget`, `shot_times` and
  `estimate_usage_sampled` price and plan it (a cost estimate assumes the most, 60 frames).
- Command line: `--frames shots`; `--estimate` assumes 60 frames for it.

## Changed
- `FrameSampling` has a new variant, `Shots`: a `match` on it without a wildcard arm must handle
  it (frename does not match on it).

# 0.14.0
## Added
- Command line: `clipscribe edit.mp4 --shots` lists the shots of an edited video (where the picture
  cuts, dissolves or fades), or with `--json` prints `shots` and `transitions` for each video.
  It runs on this computer: nothing is sent, no API key is needed. Frames chosen by shot come in a
  later release.

# 0.13.0
## Added
- Library: `detect_shots(video, cancel)` finds the shots of an edited video: cuts to the frame,
  and dissolves and fades as ranges that belong to no shot (their start can be found up to a
  third of a second late; the thresholds are still first values). It reads the clip once at
  64×36 grey and sends nothing to Claude. Returns `Shots`, `Shot`, `Transition`,
  `TransitionKind`. A clip over 30 minutes is refused (`Error::TooLong`), a file with no video is
  `Error::Unreadable`. The frame-by-shot sampling and the command line (`--shots`) come in later
  releases. `shots::find_shots` is the same on frames you decoded yourself.

# 0.12.0
## Added
- Library: `describe_moment_notifying(…, on_stage)` is `describe_moment` with a progress callback,
  like `describe`'s. The new `Stage::Released` comes as soon as the frames are read and the video
  file is closed, before the request (which can take up to two minutes): the file can be moved or
  deleted meanwhile. `Stage::Asking` and `Stage::Retrying` follow. `describe_moment` is unchanged.

# 0.11.0
## Added
- Whole folders: `clipscribe footage/ --resume --groups --json`. `--resume` skips videos already
  described (a `.clipscribe-cache.jsonl` next to them, or in `--cache-dir`) and saves each new one
  as soon as it is done, so a stopped run picks up where it left off; `--force` describes
  everything again and refreshes the cache. Library: `Cache`, `CacheKey`, `FileIdentity`.
- Several videos in work at once: `--jobs N` (default 4); a rate limit on one pauses them all.
  Results still print in input order.
- `--max-cost USD`: a budget cap. Before each request the most it can cost is set aside; a video
  that does not fit only because of others in flight waits for them, and one that could take the
  run past the cap even alone is not sent, and no new video is described (videos already in the
  cache are still shown). The message says the cap, what was spent, what the next video could
  have cost and what to do next. Library: `Budget` (`reserve_or_wait`, `Reserved`,
  `refused_usd`), `request_cost_bound`, `cached_clip`, `serve_after_stop`.
- `--groups`: groups similar footage — videos, and stretches within them, that look like the same
  shot (duplicates, re-exports, a clip stored sideways, a camera that did not move) — each group
  with a label from the descriptions, at no extra cost. Text ends with a `Groups:` section; JSON
  clip objects gain `group`, `group_label`, `stretches`, and each moment a `group`. Library:
  `group_clips(clips, &GroupOptions)`.
- `--groups=words` (**experimental**): also joins videos whose descriptions share many words (the
  same subject, even after the camera moved). Its threshold was tuned on descriptions written for
  the tests, not on real ones: it can join unrelated videos described in similar everyday words,
  miss the same subject reworded, and chain groups together on a large folder — check them.
  Library: `GroupOptions { words: true }`, off by default.
- Library: `describe_folder` runs a whole folder with `FolderEvent`s for a progress display;
  `describe_clip` describes one clip within a `Budget`; `find_videos` lists a folder's videos.

## Changed
- Every run over whole clips goes through the folder run, several videos at once; `--jobs 1`
  works one video at a time as before. With `--json`, a clip from the cache carries
  `"cached": true`, and its `usage` and `cost_usd` are what it cost when it was described, not
  what this run spent (the usage line on stderr counts only this run). The status line shows how
  many videos are done and in work.

# 0.10.0
## Added
- Library: `clipscribe::ass` reads `.ass` / `.ssa` subtitles as plain text cues: `ass::parse` (the `[Events]` section by its `Format:` line, `Dialogue:` lines only; override tags and drawings dropped, `\N` and `\n` as line breaks), `ass::existing_path(video)` (`clip.ass`, else `clip.ssa`) and `ass::load_for(video)`. Nothing else changes: `srt` and the command line still read `.srt` only, and no caller has to change.

# 0.9.0
## Added
- Command line: a batch shows a plan line (`24 videos: 41:12 of footage, ≈ $0.38 with …`), one bar for the whole run weighted by footage with cost so far and an ETA, the stage of the video in work (frames, asking the provider, retrying in 8 s), one result line per video and a summary.
- Command line: without a terminal, and with `-q`/`--quiet`, there are no bars, plan or summary: only the result lines (and warnings, and why a run stopped); `--quiet` also drops the token line.
- Library: `Stage::Retrying { after, reason }` tells a progress display that a request waits before it is sent again (`RetryReason::RateLimit` or `Temporary`); `AiProvider::complete_notifying` reports the waits, and an `AiProvider` of your own can keep using `complete` alone.

## Changed
- Library: `Stage::Asking` is now `Stage::Asking { provider: Provider }`, `Stage::Retrying` is new and `Stage` is `#[non_exhaustive]`: update `match` arms on `Stage` (`Asking { .. }`, a `Retrying { .. }` arm and a wildcard). The command line no longer says "waiting for Claude" with `--provider openai`.
- Command line: what a failed video prints on stderr is now `✗ name  message` (the file name, no `error:` prefix) and Ctrl+C prints a summary line (or `cancelled` with `--quiet`): a script that greps stderr for `error:` must change.

# 0.8.1
## Added
- The Windows `clipscribe.exe` has the app icon (Explorer, taskbar, file properties), and the README shows it; library and non-Windows builds are unchanged.

# 0.8.0
## Added
- Debugging: see exactly which images the model got. `set_debug_frames_dir(Some(dir))` (or the
  environment variable `CLIPSCRIBE_DEBUG_FRAMES=<dir>`) makes `describe`, `describe_with_tags` and
  `describe_moment` write the frames of each request to `<dir>/<video name>/` as the same JPEG
  bytes that were sent, named by time (`0012.40s.jpg`), with a `frames.json` (time, how the frame
  was picked, size). Off by default; a write error is only logged. `dump_clip_frames` writes the
  frames without sending a request. Nothing to change in code that builds `Options`.

# 0.7.0
## Added
- A main range: when a clip has a lead-in or lead-out (setting up, walking into position) around
  the one part worth keeping, the description carries it as the suggested In/Out —
  `Description::main` (`Option<MainRange>`), `"main": {"start_s", "end_s"}` (or `null`) in
  `--json`, and a `Main: m:ss–m:ss` line in the text output. Only in `important` moments mode.

## Changed
- Important moments, round 2: ranges that together cover almost the whole clip (90 % or more)
  are now dropped unless the model says the clip is really made of clearly different parts, and
  a range that only says what the summary already says is dropped. Ranges that only fill in
  the clip around the main range, or cut the main range into its parts, are dropped too (the
  main range stays). A clip like "pose, hold,
  walk away" now gets a summary plus at most the main range and the moment that stands out,
  not three tiles. Static and uniform clips still get no ranges.
- Library: `Description` has a new field `main: Option<MainRange>`; add `main: None` where you
  build a `Description` yourself. `describe::schema_for(MomentsMode)` and
  `tags::combined_schema_for(MomentsMode)` are new; `schema()` and `combined_schema()` are the
  `full` shapes as before. The `important` request carries two more required answer fields
  (`main`, `distinct_parts`), so code that builds its own request from `schema()` and parses the
  answer with `parse_answer(.., MomentsMode::Important)` should use `schema_for`.

# 0.6.0
## Added
- `describe_moment(video, at_s, window_s, subtitles, &options, cancel)`: a name and a
  one-to-two sentence description for the frame at a given time, for a marker — one small, fast
  request instead of describing the whole clip. `window_s` (`MOMENT_WINDOW_S`, 1 s, is a
  reasonable default) is how far each way to read frames and subtitles from. `--at m:ss.f` (also
  `h:mm:ss.f` or plain seconds) runs it from the command line, on exactly one video, text or
  `--json`; `--window` overrides the default window.

# 0.5.0
## Added
- ChatGPT (OpenAI) as a second provider: `--provider anthropic|openai` (default `anthropic`)
  picks the AI service; `--model` gains `gpt-4.1-mini` (the OpenAI default) and `gpt-4.1`, and
  `--api-key` falls back to `OPENAI_API_KEY` instead of `ANTHROPIC_API_KEY` when `--provider
  openai` is set.

## Changed
- Library: `Model` has a new field `provider: Provider` (`Anthropic` or `OpenAi`); every entry of
  `MODELS` already sets it, so this only matters if you build a `Model` yourself instead of
  picking one from `MODELS`.
- Library: `AiError::KeyRejected` and `AiError::OutOfCredit` changed from unit variants to
  `KeyRejected(String)` / `OutOfCredit(String)`, the provider's display name ("Anthropic" or
  "OpenAI"), so `AiError::reason()`/`stops_job()` no longer always say "Anthropic". Match them
  with a binding (`KeyRejected(provider)`) instead of the bare variant name.
- Library: `anthropic::RetryPolicy` moved to `provider::RetryPolicy` (re-exported from
  `anthropic` too, so existing code naming it still compiles).
- A request the model refused now says "The model declined to describe it" / "...suggest tags"
  instead of naming Claude specifically, since the same message covers both providers.

# 0.4.0
## Added
- Only important moments: by default, a description's moments (segments) cover only what stands
  out — none at all for a static or uniform clip, one per clearly different or standout part
  otherwise — instead of always tiling the whole clip. `--moments important|full` picks between
  the new default and the old, always-covers-the-clip behaviour.

## Changed
- Library: `Options` has a new field `moments: MomentsMode` (`Important` or `Full`); set it to
  `MomentsMode::Important` for the new default or `MomentsMode::Full` to keep today's behaviour
  exactly.
- Library: `describe::build_request` and `describe::parse_answer` each take a new `moments:
  MomentsMode` parameter; pass `MomentsMode::Full` to keep calling them the way you do today.

# 0.3.0
## Added
- Tag suggestions: `--tags tags.txt` (library: `describe_with_tags`, or `suggest_tags` for a clip
  already described) matches a clip against a closed vocabulary of tags, one per line
  (`name — hint`), with a confidence and time ranges per suggestion; the model may also propose
  short, unscored ideas for tags not in the vocabulary. `--json` gains `tags` and
  `new_tag_ideas` fields when `--tags` is used; unchanged otherwise.

# 0.2.0
## Added
- Key frames: by default, frames are chosen where the picture changes the most in each window of
  the clip's frame budget, instead of a blind fixed interval — a static shot no longer spends the
  same budget as a clip that keeps cutting to something new. `--frames keyframes|interval` picks
  between the new default and the old fixed-interval spacing.

## Changed
- Library: `Options` has a new field `frame_sampling: FrameSampling` (`KeyFrames` or `Interval`);
  set it to `FrameSampling::KeyFrames` for the new default or `FrameSampling::Interval` to keep
  today's behaviour exactly.
- Library: `frames::Clip::sample` (`frames` feature) takes a new `sampling: FrameSampling`
  parameter, right after `duration_s`; pass `FrameSampling::Interval` to keep calling it the way
  you do today.

# 0.1.0
## Added
- Describe what happens in a video clip, and when, with Claude: frames (one every 2 s, at most 60) and the clip's `.srt` go in; a one-sentence summary and time-ranged key moments come out, with the tokens billed.
- Models Claude Haiku 4.5 (default), Sonnet 5 and Opus 5, with their prices, a cost estimate before sending, and the language of the descriptions.
- `clipscribe` command line (the `cli` feature, on by default): videos or folders in, text or JSON out, `--estimate` to price a batch without sending anything, Ctrl+C to stop.
- Usable as a library: `default-features = false` drops the command line; the `frames` feature holds GStreamer and `describe`.
