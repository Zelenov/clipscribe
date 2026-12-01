//! Frames and durations of a clip for AI descriptions, read with GStreamer.
//!
//! The clip is opened paused (`uridecodebin ! videoscale ! videoconvert ! appsink`, other streams
//! sent nowhere) and, for each sample time, the pipeline seeks there and takes the one frame it
//! prerolls. Scaling comes first, so a 4K frame is never converted at full size. A seek decodes
//! about one GOP, not the whole clip.
//!
//! The orientation tag is applied here, on the small frame, rather than with `videoflip`: that
//! element is not in the GStreamer bundled for Windows, so a phone clip stored sideways comes
//! out upright on every system.

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::describe::{
    candidate_times, cue_candidates, frame_count, frame_size, sample_times,
    select_key_frames_with_extras, shot_times_with_cues, CueMoment, Frame, FrameSampling, KeyPick,
    FRAME_LONG_SIDE, MAX_DURATION_S,
};
use crate::shots::{find_shots, Shots, FRAME_HEIGHT, FRAME_WIDTH};
use crate::{Cue, Error};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

/// How long opening a clip may take before it counts as unreadable.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long [`Clip::open`] waits, after its timeout, for GStreamer to say why a file cannot be
/// read.
const ERROR_GRACE: Duration = Duration::from_secs(2);
/// How long one seek may take to deliver its frame.
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const JPEG_QUALITY: u8 = 80;

/// The frames [`Clip::sample_with_fingerprints`] read: what is sent to the model, and each one's
/// fingerprint (same order, same times), made from the same decoded picture.
pub(crate) struct Sampled {
    pub(crate) frames: Vec<Frame>,
    pub(crate) fingerprints: Vec<crate::FrameFingerprint>,
    /// The shots the frames were chosen by ([`FrameSampling::Shots`] with at least one found).
    pub(crate) shots: Option<Shots>,
    /// With `shots`, the earlier shot each one looks the same as
    /// ([`crate::shots::looks_like`], same order); empty without.
    pub(crate) looks_like: Vec<Option<usize>>,
    /// For each frame, the subtitle moment it was taken for, if any (same order as `frames`).
    pub(crate) cue_moments: Vec<Option<CueMoment>>,
    /// The fingerprint of every picture decoded, sent or not, in time order: what pauses are
    /// measured on ([`crate::describe::find_pauses`]). With key frames these are the candidates
    /// (four per frame sent); otherwise the frames sent.
    pub(crate) probes: Vec<crate::FrameFingerprint>,
}

/// The frames of the clip at `video` (open as `clip`, `duration_s` long) for `sampling`. With
/// [`FrameSampling::Shots`] this reads the clip once to find its shots ([`detect_shots`]) and
/// takes a frame from the middle of each ([`shot_times`](crate::shot_times)), more from busy
/// ones, look-alike shots sharing one when frames are short; with no shots
/// found it falls back to key frames. `cues` (the clip's subtitles, empty when it has none)
/// move key frames and shot frames to pauses and line changes, never adding a frame.
pub(crate) fn sample_clip(
    video: &Path,
    clip: &Clip,
    duration_s: f64,
    sampling: FrameSampling,
    cues: &[Cue],
    cancel: &AtomicBool,
    mut on_frame: impl FnMut(usize, usize),
) -> Result<Option<Sampled>, String> {
    if sampling != FrameSampling::Shots {
        return clip.sample_with_fingerprints(duration_s, sampling, cues, cancel, on_frame);
    }
    let (shots, activity, looks_like) = match detect_shots_with_activity(video, cancel) {
        Ok(found) => found,
        Err(Error::Cancelled) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let planned = shot_times_with_cues(&shots, Some(&activity), &looks_like, duration_s, cues);
    if planned.is_empty() {
        return clip.sample_with_fingerprints(
            duration_s,
            FrameSampling::KeyFrames,
            cues,
            cancel,
            on_frame,
        );
    }
    let times: Vec<f64> = planned.iter().map(|(t, _)| *t).collect();
    Ok(clip
        .sample_at(&times, cancel, &mut on_frame)?
        .map(|sampled| Sampled {
            shots: Some(shots),
            looks_like,
            cue_moments: planned
                .iter()
                .map(|(_, moment)| *moment)
                .take(sampled.frames.len())
                .collect(),
            ..sampled
        }))
}

/// A clip opened paused for sampling. Stopped when dropped.
pub struct Clip {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    _stop: StopOnDrop,
}

/// Stops a pipeline when dropped.
struct StopOnDrop(gst::Pipeline);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// The `file://` URI of the video at `path`.
fn file_uri(path: &Path) -> Result<url::Url, String> {
    let absolute = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    url::Url::from_file_path(&absolute)
        .map_err(|()| format!("not a file path: {}", absolute.display()))
}

fn make_element(factory: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| format!("{factory}: {e}"))
}

/// A `uridecodebin` for the video at `path`.
fn decoder(path: &Path) -> Result<gst::Element, String> {
    gst::ElementFactory::make("uridecodebin")
        .property("uri", file_uri(path)?.as_str())
        .build()
        .map_err(|e| format!("uridecodebin: {e}"))
}

impl Clip {
    /// Open the clip at `path` and wait up to `timeout` for its first frame.
    pub fn open(path: &Path, timeout: Duration) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let make = make_element;
        let pipeline = gst::Pipeline::new();
        let decode = decoder(path)?;
        let scale = make("videoscale")?;
        // At most 512 px on each side with square pixels; videoscale keeps the aspect ratio
        // within that, so the long side becomes 512.
        let scaled = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("width", gst::IntRange::new(1, FRAME_LONG_SIDE as i32))
                    .field("height", gst::IntRange::new(1, FRAME_LONG_SIDE as i32))
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            )
            .build()
            .map_err(|e| format!("capsfilter: {e}"))?;
        let convert = make("videoconvert")?;
        let sink = gst_app::AppSink::builder()
            .caps(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "RGB")
                    .build(),
            )
            .sync(false)
            .max_buffers(1)
            .build();
        pipeline
            .add_many([&decode, &scale, &scaled, &convert, sink.upcast_ref()])
            .map_err(|e| e.to_string())?;
        gst::Element::link_many([&scale, &scaled, &convert, sink.upcast_ref()])
            .map_err(|e| e.to_string())?;

        let video_in = scale
            .static_pad("sink")
            .ok_or("videoscale has no sink pad")?;
        route_streams(&pipeline, &decode, video_in);

        let clip = Self {
            _stop: StopOnDrop(pipeline.clone()),
            pipeline,
            sink,
        };
        clip.pipeline.set_state(gst::State::Paused).map_err(|_| {
            clip.bus_error()
                .unwrap_or_else(|| "cannot open".to_string())
        })?;
        let (result, state, _) = clip
            .pipeline
            .state(gst::ClockTime::from_mseconds(timeout.as_millis() as u64));
        if result.is_err() || state != gst::State::Paused {
            // A file GStreamer cannot read posts its error a moment after the state change
            // starts; under load that can be after `timeout`. Waiting a little for it gives the
            // same reason every time instead of one that depends on timing.
            return Err(clip
                .bus_error_within(ERROR_GRACE)
                .unwrap_or_else(|| "no frame in time".to_string()));
        }
        // Prerolled without a video frame: no video stream, or no decoder for it.
        if clip
            .sink
            .static_pad("sink")
            .and_then(|pad| pad.current_caps())
            .is_none()
        {
            return Err("no video stream".to_string());
        }
        Ok(clip)
    }

    /// The first error on the bus, waiting up to `wait` for one to be posted.
    fn bus_error_within(&self, wait: Duration) -> Option<String> {
        let bus = self.pipeline.bus()?;
        bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(wait.as_millis() as u64),
            &[gst::MessageType::Error],
        )
        .and_then(|message| match message.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        })
    }

    fn bus_error(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        std::iter::from_fn(|| bus.pop()).find_map(|message| match message.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        })
    }

    /// The clip's length in seconds.
    pub fn duration_s(&self) -> Option<f64> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|d| d.nseconds() as f64 / 1e9)
            .filter(|d| *d > 0.0)
    }

    /// The picture as the clip shows it, for the description file: the decoded size with its
    /// pixel aspect applied and turned by the rotation tag, and the frame rate. The rate is the
    /// container's nominal one; a variable-rate clip that has none gives its `max-framerate`
    /// (not yet the average the format asks for), and 30 when neither is known.
    pub fn source_frame(&self) -> Option<crate::describe_file::FrameInfo> {
        let scale = self
            .pipeline
            .iterate_elements()
            .into_iter()
            .flatten()
            .find(|e| e.factory().is_some_and(|f| f.name() == "videoscale"))?;
        let caps = scale.static_pad("sink")?.current_caps()?;
        let s = caps.structure(0)?;
        let width = s.get::<i32>("width").ok()?;
        let height = s.get::<i32>("height").ok()?;
        let par = s
            .get::<gst::Fraction>("pixel-aspect-ratio")
            .ok()
            .filter(|f| f.numer() > 0 && f.denom() > 0)
            .map_or(1.0, |f| f.numer() as f64 / f.denom() as f64);
        let fps = [
            s.get::<gst::Fraction>("framerate"),
            s.get::<gst::Fraction>("max-framerate"),
        ]
        .into_iter()
        .flatten()
        .find(|f| f.numer() > 0 && f.denom() > 0)
        .map_or(30.0, |f| f.numer() as f64 / f.denom() as f64);
        let (w, h) = (
            (width as f64 * par).round().max(1.0) as u32,
            height.max(1) as u32,
        );
        let turned = self
            .orientation()
            .is_some_and(|o| o.ends_with("-90") || o.ends_with("-270"));
        let (width, height) = if turned { (h, w) } else { (w, h) };
        Some(crate::describe_file::FrameInfo {
            width,
            height,
            fps: (fps * 1000.0).round() / 1000.0,
            extra: Default::default(),
        })
    }

    /// The clip's `image-orientation` tag (`rotate-90`, `flip-rotate-0`, …), from the tag
    /// events that reached the sink.
    fn orientation(&self) -> Option<String> {
        let pad = self.sink.static_pad("sink")?;
        (0..8)
            .map_while(|i| pad.sticky_event::<gst::event::Tag>(i))
            .find_map(|event| {
                event
                    .tag()
                    .get::<gst::tags::ImageOrientation>()
                    .map(|value| value.get().to_string())
            })
    }

    /// Seek to `time_s` and take the frame there: its real time and its pixels.
    fn frame_at(
        &self,
        time_s: f64,
        flags: gst::SeekFlags,
    ) -> Result<(f64, image::RgbImage), String> {
        let position = gst::ClockTime::from_nseconds((time_s * 1e9) as u64);
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | flags, position)
            .map_err(|_| "seek failed".to_string())?;
        let sample = self
            .sink
            .try_pull_preroll(gst::ClockTime::from_mseconds(
                FRAME_TIMEOUT.as_millis() as u64
            ))
            .ok_or_else(|| {
                self.bus_error()
                    .unwrap_or_else(|| "no frame after a seek".to_string())
            })?;
        let pts = sample
            .buffer()
            .and_then(|b| b.pts())
            .map_or(time_s, |t| t.nseconds() as f64 / 1e9);
        Ok((pts, to_image(&sample)?))
    }

    /// The frames of the whole clip, as JPEG: [`sample_times`] with `Interval`, or the frames
    /// [`select_key_frames`] keeps out of [`candidate_times`] with `KeyFrames` (see
    /// `describe::FrameSampling`) — skipped in favour of `sample_times` when the frame budget
    /// ([`frame_count`]) is 0 or 1, since there is then no window to choose a frame within.
    /// Stops with `Ok(None)` when `cancel` is set between two frames. `on_frame(done, total)`
    /// follows along, `total` always the number of frames that will actually be sent (as before
    /// key frames existed) even though `KeyFrames` decodes more candidates than that to choose
    /// from.
    pub fn sample(
        &self,
        duration_s: f64,
        sampling: FrameSampling,
        cancel: &AtomicBool,
        on_frame: impl FnMut(usize, usize),
    ) -> Result<Option<Vec<Frame>>, String> {
        Ok(self
            .sample_with_fingerprints(duration_s, sampling, &[], cancel, on_frame)?
            .map(|sampled| sampled.frames))
    }

    /// [`Self::sample`], with each frame's fingerprint (an 8×8 grid of average luma of the upright
    /// frame, see [`crate::FrameFingerprint`]) for grouping similar footage. With `KeyFrames`
    /// and `cues`, the subtitles' pauses and line changes ([`cue_candidates`]) are decoded too
    /// (exact seeks, after the grid) and can replace a window's pick when they score higher
    /// ([`select_key_frames_with_extras`]); the number of frames stays the same. Without cues,
    /// or with `Interval`, the cues change nothing.
    pub(crate) fn sample_with_fingerprints(
        &self,
        duration_s: f64,
        sampling: FrameSampling,
        cues: &[Cue],
        cancel: &AtomicBool,
        mut on_frame: impl FnMut(usize, usize),
    ) -> Result<Option<Sampled>, String> {
        // Below two frames' worth of budget there is no window to choose a frame within, so
        // `KeyFrames` has nothing to add over `Interval`.
        let key_frames = sampling == FrameSampling::KeyFrames && frame_count(duration_s) > 1;
        let times = if key_frames {
            candidate_times(duration_s)
        } else {
            sample_times(duration_s)
        };
        let orientation = self.orientation();
        let interval = match times.as_slice() {
            [a, b, ..] => b - a,
            _ => duration_s,
        };
        // The frame budget `on_frame`'s `total` reports: same meaning as before key frames
        // existed, even though `times` (the candidates to decode) can be denser than that. `done`
        // is `i` scaled down proportionally from the candidate loop's range into the budget's,
        // so it still counts up smoothly to `total` over the (denser) loop instead of jumping.
        let frame_budget = frame_count(duration_s).max(1);
        let cue_times = if key_frames {
            cue_candidates(cues, duration_s, Some(frame_budget))
        } else {
            Vec::new()
        };
        let candidate_total = (times.len() + cue_times.len()).max(1);
        let mut candidates: Vec<(f64, image::RgbImage)> = Vec::new();
        for (i, time_s) in times.into_iter().enumerate() {
            let done = i * frame_budget / candidate_total;
            debug_assert!(done < frame_budget, "{done} of {frame_budget}");
            on_frame(done, frame_budget);
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let fast = gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_NEAREST;
            let (mut pts, mut image) = match self.frame_at(time_s, fast) {
                Ok(frame) => frame,
                // Past the end of the picture (the sound runs longer): the frames so far are
                // the whole picture.
                Err(_) if !candidates.is_empty() => break,
                Err(e) => return Err(e),
            };
            let last = candidates.last().map(|(t, _)| *t);
            if needs_exact(pts, time_s, last, interval) {
                (pts, image) = match self.frame_at(time_s, gst::SeekFlags::ACCURATE) {
                    Ok(frame) => frame,
                    Err(_) if !candidates.is_empty() => break,
                    Err(e) => return Err(e),
                };
                if last.is_some_and(|last| pts <= last + 1e-3) {
                    continue;
                }
            }
            candidates.push((pts, image));
        }
        // The subtitle moments, each at its own time; one past the end of the picture is
        // dropped, like the rest of the grid there.
        let picture_end = candidates.last().map_or(0.0, |(t, _)| *t);
        let mut extras: Vec<(f64, image::RgbImage, CueMoment)> = Vec::new();
        // With no more grid candidates than frames every one is sent: nothing to choose.
        let usable = if candidates.len() > frame_budget {
            cue_times.as_slice()
        } else {
            &[]
        };
        for (k, (time_s, moment)) in usable.iter().enumerate() {
            let done = (candidate_total - cue_times.len() + k) * frame_budget / candidate_total;
            on_frame(done, frame_budget);
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if *time_s > picture_end + interval {
                break;
            }
            if let Ok((pts, image)) = self.frame_at(*time_s, gst::SeekFlags::ACCURATE) {
                extras.push((pts, image, *moment));
            }
        }
        // Before orientation: turning every picture the same way changes no difference between
        // two of them, which is all pauses look at.
        let grid: Vec<(f64, Vec<u8>)> = candidates
            .iter()
            .map(|(t, image)| (*t, fingerprint(image)))
            .collect();
        let scored: Vec<(f64, Vec<u8>, f64)> = extras
            .iter()
            .map(|(t, image, moment)| (*t, fingerprint(image), moment.bonus()))
            .collect();
        let mut probes: Vec<crate::FrameFingerprint> = grid
            .iter()
            .map(|(t, f)| (*t, f))
            .chain(scored.iter().map(|(t, f, _)| (*t, f)))
            .map(|(time_s, fingerprint)| crate::FrameFingerprint {
                time_s,
                fingerprint: fingerprint.clone(),
            })
            .collect();
        probes.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
        let chosen: Vec<(f64, image::RgbImage, Option<CueMoment>)> = if key_frames {
            let mut picks: Vec<(f64, image::RgbImage, Option<CueMoment>)> =
                select_key_frames_with_extras(&grid, &scored, frame_budget)
                    .into_iter()
                    .map(|pick| match pick {
                        KeyPick::Grid(i) => (candidates[i].0, candidates[i].1.clone(), None),
                        KeyPick::Extra(e) => (extras[e].0, extras[e].1.clone(), Some(extras[e].2)),
                    })
                    .collect();
            // An extra can sit a little before or after its window's other candidates: keep
            // time order, and one frame per time.
            picks.sort_by(|a, b| a.0.total_cmp(&b.0));
            picks.dedup_by(|b, a| b.0 <= a.0 + 1e-3);
            picks
        } else {
            candidates
                .into_iter()
                .map(|(t, image)| (t, image, None))
                .collect()
        };
        let mut frames = Vec::with_capacity(chosen.len());
        let mut fingerprints = Vec::with_capacity(chosen.len());
        let mut cue_moments = Vec::with_capacity(chosen.len());
        for (time_s, image, moment) in chosen {
            let upright = orient(image, orientation.as_deref());
            fingerprints.push(crate::FrameFingerprint {
                time_s,
                fingerprint: fingerprint(&upright),
            });
            frames.push(Frame {
                time_s,
                jpeg: to_jpeg(upright)?,
            });
            cue_moments.push(moment);
        }
        Ok(Some(Sampled {
            frames,
            fingerprints,
            shots: None,
            looks_like: Vec::new(),
            cue_moments,
            probes,
        }))
    }

    /// One frame at each of `times` (exact seeks, in order), for [`sample_clip`]. A time past the
    /// end of the picture ends the list early; `Ok(None)` when `cancel` is set between two frames.
    fn sample_at(
        &self,
        times: &[f64],
        cancel: &AtomicBool,
        on_frame: &mut impl FnMut(usize, usize),
    ) -> Result<Option<Sampled>, String> {
        let orientation = self.orientation();
        let mut frames = Vec::with_capacity(times.len());
        let mut fingerprints = Vec::with_capacity(times.len());
        for (i, time_s) in times.iter().enumerate() {
            on_frame(i, times.len());
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let (pts, image) = match self.frame_at(*time_s, gst::SeekFlags::ACCURATE) {
                Ok(frame) => frame,
                Err(_) if !frames.is_empty() => break,
                Err(e) => return Err(e),
            };
            let upright = orient(image, orientation.as_deref());
            fingerprints.push(crate::FrameFingerprint {
                time_s: pts,
                fingerprint: fingerprint(&upright),
            });
            frames.push(Frame {
                time_s: pts,
                jpeg: to_jpeg(upright)?,
            });
        }
        Ok(Some(Sampled {
            cue_moments: vec![None; frames.len()],
            frames,
            probes: fingerprints.clone(),
            fingerprints,
            shots: None,
            looks_like: Vec::new(),
        }))
    }

    /// The frame at `at_s`, plus one on each side `window_s` away — for [`describe_moment`],
    /// never more than three frames, so always exact seeks: nothing like `sample`'s care to keep
    /// a whole clip's worth of seeks cheap is needed here. `at_s` and the window are clamped to
    /// the clip's own duration, so a caller need not know it. `Ok(None)` when `cancel` is set
    /// between two frames.
    ///
    /// [`describe_moment`]: crate::describe_moment
    pub fn sample_moment(
        &self,
        at_s: f64,
        window_s: f64,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<Frame>>, String> {
        let duration_s = self.duration_s().unwrap_or(at_s).max(0.0);
        let at_s = at_s.clamp(0.0, duration_s);
        let window_s = window_s.max(0.0);
        let mut times = vec![
            (at_s - window_s).max(0.0),
            at_s,
            (at_s + window_s).min(duration_s),
        ];
        times.sort_by(f64::total_cmp);
        times.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
        let orientation = self.orientation();
        let mut frames = Vec::with_capacity(times.len());
        for time_s in times {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let (pts, image) = match self.frame_at(time_s, gst::SeekFlags::ACCURATE) {
                Ok(frame) => frame,
                // A seek right at the clip's own duration can land past the last decodable
                // frame; skip it once at least one frame (closer to `at_s`) is already in hand,
                // the same tolerance `sample` gives a whole clip's last window.
                Err(_) if !frames.is_empty() => continue,
                Err(e) => return Err(e),
            };
            frames.push(Frame {
                time_s: pts,
                jpeg: to_jpeg(orient(image, orientation.as_deref()))?,
            });
        }
        Ok(Some(frames))
    }
}

/// The luma spread (standard deviation, 0–255) below which a frame is one flat colour: JPEG
/// noise on a black or solid frame stays well under it, while a dark but real scene (night,
/// a dim room) has edges and texture well above it.
const BLANK_LUMA_SPREAD: f64 = 4.0;

/// Whether every frame is one flat colour — a black, white or blank picture with nothing to
/// describe. A frame that cannot be decoded is not blank (the request decides about it).
pub(crate) fn all_blank(frames: &[Frame]) -> bool {
    !frames.is_empty()
        && frames.iter().all(|frame| {
            image::load_from_memory_with_format(&frame.jpeg, image::ImageFormat::Jpeg)
                .is_ok_and(|image| luma_spread(&image.to_luma8()) < BLANK_LUMA_SPREAD)
        })
}

/// The standard deviation of a greyscale picture's pixel values.
fn luma_spread(image: &image::GrayImage) -> f64 {
    let n = image.pixels().len().max(1) as f64;
    let mean = image.pixels().map(|p| f64::from(p[0])).sum::<f64>() / n;
    let variance = image
        .pixels()
        .map(|p| (f64::from(p[0]) - mean).powi(2))
        .sum::<f64>()
        / n;
    variance.sqrt()
}

/// A small grid of average luma values (Rec. 601 weights), cheap to compare between frames: how
/// much the picture changed between two candidates is [`describe::select_key_frames`]'s job, on
/// the byte differences of what this returns.
const FINGERPRINT_GRID: (u32, u32) = (8, 8);

fn fingerprint(image: &image::RgbImage) -> Vec<u8> {
    let (gw, gh) = FINGERPRINT_GRID;
    let (w, h) = image.dimensions();
    (0..gh)
        .flat_map(|gy| (0..gw).map(move |gx| (gx, gy)))
        .map(|(gx, gy)| {
            let x0 = gx * w / gw;
            let x1 = ((gx + 1) * w / gw).max(x0 + 1).min(w);
            let y0 = gy * h / gh;
            let y1 = ((gy + 1) * h / gh).max(y0 + 1).min(h);
            let mut sum: u64 = 0;
            let mut count: u64 = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = image.get_pixel(x, y);
                    sum += u64::from(
                        u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114,
                    );
                    count += 1;
                }
            }
            (sum / count.max(1) / 1000) as u8
        })
        .collect()
}

/// Whether a keyframe seek to `target` that landed on `snapped` must be redone exactly:
/// keyframes further apart than the sampling interval snap to a frame already taken, or to one
/// far from the time asked for. Seeking to the exact time instead keeps the frames in order,
/// labelled with times near their samples, and bills no frame twice.
fn needs_exact(snapped: f64, target: f64, last: Option<f64>, interval: f64) -> bool {
    last.is_some_and(|last| snapped <= last + 1e-3) || (snapped - target).abs() > interval / 2.0
}

/// `image` turned upright as the clip's orientation tag says: `rotate-N` turns it N° clockwise,
/// `flip-rotate-N` mirrors it left to right first.
fn orient(image: image::RgbImage, orientation: Option<&str>) -> image::RgbImage {
    use image::imageops::{flip_horizontal, rotate180, rotate270, rotate90};
    let Some(tag) = orientation else {
        return image;
    };
    let (flip, rotation) = match tag.strip_prefix("flip-") {
        Some(rest) => (true, rest),
        None => (false, tag),
    };
    let image = if flip { flip_horizontal(&image) } else { image };
    match rotation {
        "rotate-90" => rotate90(&image),
        "rotate-180" => rotate180(&image),
        "rotate-270" => rotate270(&image),
        _ => image,
    }
}

/// The RGB pixels of a sample, rows packed.
fn to_image(sample: &gst::Sample) -> Result<image::RgbImage, String> {
    let caps = sample.caps().ok_or("frame without caps")?;
    let info = gst_video::VideoInfo::from_caps(caps).map_err(|e| e.to_string())?;
    let buffer = sample.buffer().ok_or("frame without data")?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
        .map_err(|_| "unreadable frame".to_string())?;
    let (width, height) = (info.width(), info.height());
    let stride = frame.plane_stride()[0] as usize;
    let data = frame.plane_data(0).map_err(|e| e.to_string())?;
    let row = width as usize * 3;
    let mut pixels = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        let start = y * stride;
        pixels.extend_from_slice(data.get(start..start + row).ok_or("short frame")?);
    }
    image::RgbImage::from_raw(width, height, pixels).ok_or_else(|| "bad frame size".to_string())
}

/// Encode a frame as JPEG, first scaling it down if the pipeline could not (its long side is
/// still over 512 px).
fn to_jpeg(image: image::RgbImage) -> Result<Vec<u8>, String> {
    let (w, h) = frame_size(image.width(), image.height());
    let image = if (w, h) == image.dimensions() {
        image
    } else {
        image::imageops::resize(&image, w, h, image::imageops::FilterType::Triangle)
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut jpeg), JPEG_QUALITY)
        .encode_image(&image)
        .map_err(|e| e.to_string())?;
    Ok(jpeg)
}

/// Send the first video stream of `decode` to `video_in`; everything else (sound, a second video
/// stream) to a sink of its own that drops it, so no stream stalls the others.
fn route_streams(pipeline: &gst::Pipeline, decode: &gst::Element, video_in: gst::Pad) {
    // Weak: the pipeline owns the decoder that owns this closure.
    let bin = pipeline.downgrade();
    decode.connect_pad_added(move |_, pad| {
        let is_video = pad
            .current_caps()
            .or_else(|| Some(pad.query_caps(None)))
            .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with("video/")))
            .unwrap_or(false);
        if is_video && !video_in.is_linked() && pad.link(&video_in).is_ok() {
            return;
        }
        let Ok(drop) = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
        else {
            return;
        };
        let Some(bin) = bin.upgrade() else {
            return;
        };
        if bin.add(&drop).is_ok() {
            let _ = drop.sync_state_with_parent();
            if let Some(sink_pad) = drop.static_pad("sink") {
                let _ = pad.link(&sink_pad);
            }
        }
    });
}

/// The shots of the clip at `video`: one continuous decode to 64×36 grey frames, then
/// [`find_shots`]. Blocks for about as long as decoding the clip takes; `cancel` stops it. Every
/// frame is kept in memory (2.3 KB), so a clip over [`MAX_DURATION_S`] is refused with
/// [`Error::TooLong`]. Frames are not rotated (cuts do not depend on it); times are the clip's.
pub fn detect_shots(video: &Path, cancel: &AtomicBool) -> Result<Shots, Error> {
    detect_shots_with_activity(video, cancel).map(|(shots, ..)| shots)
}

/// [`detect_shots`], how busy each shot is ([`crate::shots::shot_activity`]) and which earlier
/// shot each looks the same as ([`crate::shots::looks_like`]), both in shot order, from the same
/// decode.
pub(crate) fn detect_shots_with_activity(
    video: &Path,
    cancel: &AtomicBool,
) -> Result<(Shots, Vec<f32>, crate::shots::LooksLike), Error> {
    if let Some(duration_s) = clip_duration_s(video).filter(|d| *d > MAX_DURATION_S) {
        return Err(Error::TooLong(duration_s));
    }
    let unreadable = Error::Unreadable;
    gst::init().map_err(|e| unreadable(e.to_string()))?;
    let pipeline = gst::Pipeline::new();
    let decode = decoder(video).map_err(unreadable)?;
    let scale = make_element("videoscale").map_err(unreadable)?;
    let convert = make_element("videoconvert").map_err(unreadable)?;
    let sink = gst_app::AppSink::builder()
        .caps(
            &gst::Caps::builder("video/x-raw")
                .field("format", "GRAY8")
                .field("width", FRAME_WIDTH as i32)
                .field("height", FRAME_HEIGHT as i32)
                .build(),
        )
        .sync(false)
        .max_buffers(16)
        .build();
    pipeline
        .add_many([&decode, &scale, &convert, sink.upcast_ref()])
        .map_err(|e| unreadable(e.to_string()))?;
    gst::Element::link_many([&scale, &convert, sink.upcast_ref()])
        .map_err(|e| unreadable(e.to_string()))?;
    let video_in = scale
        .static_pad("sink")
        .ok_or_else(|| unreadable("videoscale has no sink pad".to_string()))?;
    route_streams(&pipeline, &decode, video_in);
    let _stop = StopOnDrop(pipeline.clone());
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| unreadable("cannot open".to_string()))?;

    let bus = pipeline
        .bus()
        .ok_or_else(|| unreadable("no bus".to_string()))?;
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut times = Vec::new();
    let mut last_end = 0.0f64;
    // A file with no video stream never posts EOS (the sink is never fed), so a silent pipeline
    // is an error after a while, like `Clip::open`'s timeout.
    let mut quiet_since = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) {
            quiet_since = std::time::Instant::now();
            let buffer = sample
                .buffer()
                .ok_or_else(|| unreadable("frame without data".to_string()))?;
            let map = buffer
                .map_readable()
                .map_err(|_| unreadable("unreadable frame".to_string()))?;
            if map.len() < FRAME_WIDTH * FRAME_HEIGHT {
                return Err(unreadable("short frame".to_string()));
            }
            let pts = buffer.pts().map_or(last_end, |t| t.nseconds() as f64 / 1e9);
            last_end = pts + buffer.duration().map_or(0.0, |t| t.nseconds() as f64 / 1e9);
            frames.push(map[..FRAME_WIDTH * FRAME_HEIGHT].to_vec());
            times.push(pts);
        } else if sink.is_eos() {
            break;
        } else if quiet_since.elapsed()
            > if frames.is_empty() {
                OPEN_TIMEOUT
            } else {
                FRAME_TIMEOUT
            }
        {
            return Err(unreadable(if frames.is_empty() {
                "no video stream".to_string()
            } else {
                "no frame in time".to_string()
            }));
        }
        while let Some(message) = bus.pop() {
            if let gst::MessageView::Error(e) = message.view() {
                return Err(unreadable(e.error().to_string()));
            }
        }
    }
    if frames.is_empty() {
        return Err(unreadable("no video stream".to_string()));
    }
    let shots = find_shots(&frames, &times, last_end);
    let activity = crate::shots::shot_activity(&frames, &times, &shots);
    let looks_like = crate::shots::looks_like(&frames, &times, &shots);
    Ok((shots, activity, looks_like))
}

/// The picture of the video at `path` as the description file records it (see
/// [`Clip::source_frame`]), and its length in seconds.
pub fn probe_frame(path: &Path) -> Result<(crate::describe_file::FrameInfo, f64), Error> {
    let clip = Clip::open(path, OPEN_TIMEOUT).map_err(Error::Unreadable)?;
    let frame = clip
        .source_frame()
        .ok_or_else(|| Error::Unreadable("no video size".to_string()))?;
    let duration_s = clip
        .duration_s()
        .ok_or_else(|| Error::Unreadable("no duration".to_string()))?;
    Ok((frame, duration_s))
}

/// The length in seconds of the clip at `path`, for an estimate before describing it; `None`
/// when it could not be read within [`OPEN_TIMEOUT`].
pub fn clip_duration_s(path: &Path) -> Option<f64> {
    Clip::open(path, OPEN_TIMEOUT)
        .map_err(|e| log::info!("clipscribe: cannot read {}: {e}", path.display()))
        .ok()
        .and_then(|clip| clip.duration_s())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::path::PathBuf;

    #[cfg(target_os = "linux")]
    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// The clips of `tests/clips.txt`, which CI decodes on Linux.
    #[cfg(target_os = "linux")]
    fn ci_clips() -> Vec<PathBuf> {
        std::fs::read_to_string(repo().join("tests/clips.txt"))
            .expect("clip list")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| repo().join(l))
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_frame_gives_the_picture_as_shown() {
        let (frame, duration_s) =
            probe_frame(&repo().join("tests/clips/file_example_MP4_480_1_5MG.mp4")).expect("probe");
        assert_eq!((frame.width, frame.height), (480, 270));
        assert_eq!(frame.fps, 30.0);
        assert!(duration_s > 1.0);
        // A 90° rotation tag turns the picture: portrait as a phone shows it.
        let (rotated, _) = probe_frame(&repo().join("tests/clips/rotated-90.mp4")).expect("probe");
        assert_eq!((rotated.width, rotated.height), (270, 480));
    }

    fn jpeg_size(jpeg: &[u8]) -> (u32, u32) {
        image::load_from_memory(jpeg)
            .expect("jpeg")
            .to_rgb8()
            .dimensions()
    }

    /// Linux only, like the self-test: the Windows CI job has a build-only GStreamer.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_ci_clip_gives_its_frames_fast_and_within_512_px() {
        for path in ci_clips() {
            let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
            let duration = clip.duration_s().expect("duration");
            let started = std::time::Instant::now();
            let frames = clip
                .sample(
                    duration,
                    FrameSampling::KeyFrames,
                    &AtomicBool::new(false),
                    |_, _| {},
                )
                .expect("frames")
                .expect("not cancelled");
            let expected = sample_times(duration).len();
            assert!(
                !frames.is_empty() && frames.len() <= expected,
                "{}: {} of {expected}",
                path.display(),
                frames.len()
            );
            // Logged, with only a generous bound, so a loaded CI runner does not flake.
            let per_frame = started.elapsed() / frames.len() as u32;
            eprintln!(
                "{}: {} frames, {per_frame:?} each",
                path.display(),
                frames.len()
            );
            assert!(
                per_frame < Duration::from_secs(5),
                "{}: {per_frame:?}",
                path.display()
            );
            for frame in &frames {
                let (w, h) = jpeg_size(&frame.jpeg);
                assert_eq!(w.max(h), FRAME_LONG_SIDE.min(w.max(h)));
                assert!(frame.time_s >= 0.0 && frame.time_s <= duration + 0.1);
            }
            let times: Vec<f64> = frames.iter().map(|f| f.time_s).collect();
            assert!(
                times.windows(2).all(|w| w[0] < w[1]),
                "no duplicates: {times:?}"
            );
        }
    }

    /// A phone clip stored landscape with a 90° rotation tag comes out portrait.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_rotated_clip_comes_out_upright() {
        let path = repo().join("tests/clips/rotated-90.mp4");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let frames = clip
            .sample(
                clip.duration_s().expect("duration"),
                FrameSampling::KeyFrames,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .expect("frames")
            .expect("not cancelled");
        let (w, h) = jpeg_size(&frames[0].jpeg);
        assert!(h > w, "portrait: {w}×{h}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_cancel_stops_between_frames() {
        let clip = Clip::open(&ci_clips()[0], Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        assert!(clip
            .sample(
                duration,
                FrameSampling::KeyFrames,
                &AtomicBool::new(true),
                |_, _| {}
            )
            .expect("ok")
            .is_none());
    }

    /// `Interval` reproduces today's fixed-interval timestamps exactly, frame for frame.
    #[cfg(target_os = "linux")]
    #[test]
    fn interval_sampling_matches_sample_times() {
        for path in ci_clips() {
            let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
            let duration = clip.duration_s().expect("duration");
            let frames = clip
                .sample(
                    duration,
                    FrameSampling::Interval,
                    &AtomicBool::new(false),
                    |_, _| {},
                )
                .expect("frames")
                .expect("not cancelled");
            let times: Vec<f64> = frames.iter().map(|f| f.time_s).collect();
            let expected = sample_times(duration);
            assert_eq!(times.len(), expected.len(), "{}", path.display());
            for (got, want) in times.iter().zip(&expected) {
                assert!(
                    (got - want).abs() <= 1.0,
                    "{}: {got} vs {want}",
                    path.display()
                );
            }
        }
    }

    /// `sample_moment` on a real clip: one frame per requested time, in order, clamped to the
    /// clip's own duration, and never more than the three times asked for.
    #[cfg(target_os = "linux")]
    #[test]
    fn sample_moment_reads_a_frame_around_a_real_time() {
        for path in ci_clips() {
            let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
            let duration = clip.duration_s().expect("duration");
            let at = duration / 2.0;
            let frames = clip
                .sample_moment(at, 1.0, &AtomicBool::new(false))
                .expect("frames")
                .expect("not cancelled");
            assert!(!frames.is_empty(), "{}", path.display());
            assert!(frames.len() <= 3, "{}: {}", path.display(), frames.len());
            assert!(
                frames.windows(2).all(|w| w[0].time_s <= w[1].time_s),
                "{}: not in order",
                path.display()
            );
            for frame in &frames {
                assert!(
                    frame.time_s >= 0.0 && frame.time_s <= duration + 1e-3,
                    "{}: {} outside 0..={duration}",
                    path.display(),
                    frame.time_s
                );
                assert!(!frame.jpeg.is_empty(), "{}", path.display());
            }
        }
    }

    /// A time past the end, or a window reaching below zero, is clamped rather than failing.
    #[cfg(target_os = "linux")]
    #[test]
    fn sample_moment_clamps_a_time_and_window_outside_the_clip() {
        let path = ci_clips().into_iter().next().expect("at least one clip");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let past_the_end = clip
            .sample_moment(duration + 100.0, 1.0, &AtomicBool::new(false))
            .expect("frames")
            .expect("not cancelled");
        assert!(!past_the_end.is_empty());
        assert!(past_the_end.iter().all(|f| f.time_s <= duration + 1e-3));

        let near_zero = clip
            .sample_moment(0.0, 1.0, &AtomicBool::new(false))
            .expect("frames")
            .expect("not cancelled");
        assert!(!near_zero.is_empty());
        assert!(near_zero.iter().all(|f| f.time_s >= 0.0));
    }

    /// A negative `window_s` (never produced by the CLI or the library's own default, but not
    /// ruled out by the type) clamps to zero instead of reading nonsensical times.
    #[cfg(target_os = "linux")]
    #[test]
    fn sample_moment_clamps_a_negative_window_to_zero() {
        let path = ci_clips().into_iter().next().expect("at least one clip");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let at = duration / 2.0;
        let frames = clip
            .sample_moment(at, -5.0, &AtomicBool::new(false))
            .expect("frames")
            .expect("not cancelled");
        assert!(!frames.is_empty());
        for frame in &frames {
            assert!((frame.time_s - at).abs() < 1e-2, "{}", frame.time_s);
        }
    }

    /// Key frames never exceed the same budget `Interval` uses, on real clips (not just the
    /// synthetic fingerprints `describe::select_key_frames` is unit-tested with).
    #[cfg(target_os = "linux")]
    #[test]
    fn key_frames_stay_within_the_interval_budget() {
        for path in ci_clips() {
            let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
            let duration = clip.duration_s().expect("duration");
            let key_frames = clip
                .sample(
                    duration,
                    FrameSampling::KeyFrames,
                    &AtomicBool::new(false),
                    |_, _| {},
                )
                .expect("frames")
                .expect("not cancelled");
            let interval_times = sample_times(duration);
            eprintln!(
                "{}: keyframes {:.1?}\n{}: interval  {:.1?}",
                path.display(),
                key_frames.iter().map(|f| f.time_s).collect::<Vec<_>>(),
                path.display(),
                interval_times
            );
            assert!(
                key_frames.len() <= interval_times.len(),
                "{}: {} key frames vs {} interval frames",
                path.display(),
                key_frames.len(),
                interval_times.len()
            );
        }
    }

    /// `on_frame`'s `total` is always the real frame budget (`frame_count`), the same meaning it
    /// had before key frames existed, even though `KeyFrames` decodes many more candidates than
    /// that: frename shows this number and sizes its progress ETA from it, so it must still match
    /// how many frames actually get sent, not how many candidates got decoded along the way.
    #[cfg(target_os = "linux")]
    #[test]
    fn progress_total_is_the_frame_budget_not_the_candidate_count() {
        let path = ci_clips().into_iter().next().expect("a test clip");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let budget = frame_count(duration);
        let mut totals_seen = Vec::new();
        let frames = clip
            .sample(
                duration,
                FrameSampling::KeyFrames,
                &AtomicBool::new(false),
                |_, total| {
                    totals_seen.push(total);
                },
            )
            .expect("frames")
            .expect("not cancelled");
        assert!(!totals_seen.is_empty());
        assert!(
            totals_seen.iter().all(|&t| t == budget),
            "{totals_seen:?} vs budget {budget}"
        );
        assert_eq!(frames.len(), budget, "the budget the caller was shown");
    }

    /// A clip whose sound runs longer than its picture gives the frames of the picture.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_picture_shorter_than_the_sound_gives_its_frames() {
        let dir = std::env::temp_dir().join(format!("clipscribe-frames-av-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let clip_path = dir.join("short-picture.mkv");
        let made = std::process::Command::new("gst-launch-1.0")
            .args([
                "-q",
                "videotestsrc",
                "num-buffers=40",
                "!",
                "video/x-raw,framerate=10/1,width=64,height=48",
                "!",
                "jpegenc",
                "!",
                "matroskamux",
                "name=mux",
                "!",
                "filesink",
            ])
            .arg(format!("location={}", clip_path.display()))
            .args([
                "audiotestsrc",
                "num-buffers=430",
                "!",
                "audio/x-raw,rate=44100",
                "!",
                "mux.",
            ])
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("gst-launch-1.0 could not make the test clip: skipped");
            return;
        }
        let clip = Clip::open(&clip_path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let frames = clip
            .sample(
                duration,
                FrameSampling::KeyFrames,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .expect("the picture's frames")
            .expect("not cancelled");
        assert!(!frames.is_empty());
        assert!(
            frames.iter().all(|f| f.time_s <= 4.5),
            "{:?}",
            frames.iter().map(|f| f.time_s).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Below two frames' worth of budget (`frame_count(duration_s) <= 1`), `KeyFrames` takes
    /// `sample_times`'s single midpoint frame directly, the same as `Interval` — there is no
    /// window to choose a frame within — on a real decoded clip, not just the pure-math check in
    /// `describe::tests`. Like `a_picture_shorter_than_the_sound_gives_its_frames` above, this
    /// needs `gst-launch-1.0` to build its fixture and skips (still passing) without it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_very_short_clip_gets_sample_times_midpoint_frame_with_key_frames_too() {
        let dir =
            std::env::temp_dir().join(format!("clipscribe-frames-short-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let clip_path = dir.join("very-short.mkv");
        let made = std::process::Command::new("gst-launch-1.0")
            .args([
                "-q",
                "videotestsrc",
                "num-buffers=10",
                "!",
                "video/x-raw,framerate=10/1,width=64,height=48",
                "!",
                "jpegenc",
                "!",
                "matroskamux",
                "!",
                "filesink",
            ])
            .arg(format!("location={}", clip_path.display()))
            .status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("gst-launch-1.0 could not make the test clip: skipped");
            return;
        }
        let clip = Clip::open(&clip_path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        assert!(duration < 2.0, "1 s clip: {duration}");
        assert_eq!(frame_count(duration), 1);
        let key_frames = clip
            .sample(
                duration,
                FrameSampling::KeyFrames,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .expect("frames")
            .expect("not cancelled");
        let interval_frames = clip
            .sample(
                duration,
                FrameSampling::Interval,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .expect("frames")
            .expect("not cancelled");
        assert_eq!(key_frames.len(), 1);
        assert_eq!(key_frames[0].time_s, interval_frames[0].time_s);
        assert_eq!(key_frames[0].time_s, sample_times(duration)[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_a_video_is_unreadable() {
        let dir = std::env::temp_dir().join(format!("clipscribe-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let fake = dir.join("fake.mp4");
        std::fs::write(&fake, b"not a movie").expect("write");
        assert_eq!(clip_duration_s(&fake), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_gives_gstreamers_reason_even_after_a_timeout() {
        // A zero timeout runs out before GStreamer has looked at the file: the reason must still
        // be GStreamer's own, the same as with time to spare, not "no frame in time".
        let dir = std::env::temp_dir().join(format!("clipscribe-grace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("not-a-video.mp4");
        std::fs::write(&path, b"this is not a video").expect("file");
        let reason = |timeout: Duration| match Clip::open(&path, timeout) {
            Ok(_) => panic!("opened a file that is not a video"),
            Err(e) => e,
        };
        let with_time = reason(OPEN_TIMEOUT);
        assert_ne!(with_time, "no frame in time");
        for _ in 0..3 {
            assert_eq!(reason(Duration::ZERO), with_time);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With keyframes every 10 s and a frame asked for every 2 s, every sample that snapped to a
    /// keyframe taken already or far away is sought exactly, so times only go forward.
    #[test]
    fn sparse_keyframes_are_sought_exactly() {
        let keyframes = [0.0, 10.0, 20.0];
        let snap = |t: f64| {
            *keyframes
                .iter()
                .min_by(|a, b| (*a - t).abs().total_cmp(&(*b - t).abs()))
                .expect("keyframes")
        };
        let mut taken: Vec<f64> = Vec::new();
        for i in 0..10 {
            let target = f64::from(i) * 2.0;
            let snapped = snap(target);
            let time = if needs_exact(snapped, target, taken.last().copied(), 2.0) {
                target
            } else {
                snapped
            };
            taken.push(time);
        }
        assert!(taken.windows(2).all(|w| w[0] < w[1]), "{taken:?}");
        assert!(taken
            .iter()
            .enumerate()
            .all(|(i, t)| (t - i as f64 * 2.0).abs() <= 1.0));
    }

    #[test]
    fn the_orientation_tag_turns_frames_upright() {
        // A 2×1 frame: red on the left, blue on the right.
        let mut frame = image::RgbImage::new(2, 1);
        frame.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        frame.put_pixel(1, 0, image::Rgb([0, 0, 255]));
        let red = image::Rgb([255, 0, 0]);

        assert_eq!(orient(frame.clone(), None), frame);
        assert_eq!(orient(frame.clone(), Some("rotate-0")), frame);
        let turned = orient(frame.clone(), Some("rotate-90"));
        assert_eq!(turned.dimensions(), (1, 2));
        assert_eq!(
            *turned.get_pixel(0, 0),
            red,
            "clockwise: the left edge goes up"
        );
        let turned = orient(frame.clone(), Some("rotate-270"));
        assert_eq!(*turned.get_pixel(0, 1), red);
        assert_eq!(
            *orient(frame.clone(), Some("rotate-180")).get_pixel(1, 0),
            red
        );
        assert_eq!(
            *orient(frame.clone(), Some("flip-rotate-0")).get_pixel(1, 0),
            red
        );
        let flipped = orient(frame, Some("flip-rotate-90"));
        assert_eq!(
            (flipped.dimensions(), *flipped.get_pixel(0, 1)),
            ((1, 2), red)
        );
    }

    #[test]
    fn large_frames_are_scaled_down_on_encode() {
        let jpeg = to_jpeg(image::RgbImage::new(1080, 1920)).expect("jpeg");
        assert_eq!(jpeg_size(&jpeg), (288, 512));
    }

    #[test]
    fn a_solid_frame_fingerprints_to_one_flat_value() {
        let mut white = image::RgbImage::new(16, 16);
        white
            .pixels_mut()
            .for_each(|p| *p = image::Rgb([255, 255, 255]));
        let fp = fingerprint(&white);
        assert_eq!(fp.len(), 64);
        assert!(fp.iter().all(|&v| v == 255), "{fp:?}");

        let black = image::RgbImage::new(16, 16);
        assert!(fingerprint(&black).iter().all(|&v| v == 0));
    }

    #[test]
    fn a_split_frame_fingerprints_differently_on_each_side() {
        let mut split = image::RgbImage::new(16, 16);
        for (x, _y, p) in split.enumerate_pixels_mut() {
            *p = if x < 8 {
                image::Rgb([0, 0, 0])
            } else {
                image::Rgb([255, 255, 255])
            };
        }
        let fp = fingerprint(&split);
        // The 8x8 grid's left half comes from the black side, the right half from the white one.
        for gy in 0..8 {
            for gx in 0..4 {
                assert_eq!(fp[gy * 8 + gx], 0);
            }
            for gx in 4..8 {
                assert_eq!(fp[gy * 8 + gx], 255);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn shots_sampling_takes_one_frame_from_inside_every_shot() {
        let path = repo().join("tests/clips/shots-edit.mp4");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let cancel = AtomicBool::new(false);
        let shots = detect_shots(&path, &cancel).expect("shots");
        let sampled = sample_clip(
            &path,
            &clip,
            duration,
            FrameSampling::Shots,
            &[],
            &cancel,
            |_, _| {},
        )
        .expect("frames")
        .expect("not cancelled");
        // Every shot has a frame; the budget of a 10 s clip (5) allows one more, for a busy shot.
        assert_eq!(
            sampled.frames.len(),
            crate::describe::frame_count(duration).max(shots.shots.len())
        );
        assert_eq!(sampled.fingerprints.len(), sampled.frames.len());
        let inside =
            |t: f64, shot: &crate::shots::Shot| t >= shot.start_s - 0.05 && t <= shot.end_s + 0.05;
        for frame in &sampled.frames {
            assert!(
                shots.shots.iter().any(|shot| inside(frame.time_s, shot)),
                "frame at {:.2} in no shot",
                frame.time_s
            );
        }
        for shot in &shots.shots {
            assert!(
                sampled.frames.iter().any(|f| inside(f.time_s, shot)),
                "no frame in shot {:.2}–{:.2}",
                shot.start_s,
                shot.end_s
            );
        }
        // Cancelled before the first frame.
        let stop = AtomicBool::new(true);
        assert!(sample_clip(
            &path,
            &clip,
            duration,
            FrameSampling::Shots,
            &[],
            &stop,
            |_, _| {}
        )
        .expect("no error")
        .is_none());
    }

    /// `tests/clips/look-alike-edit.mp4`: two cameras cut back and forth every 1.5 s for 12 s
    /// (the turning Earth, a test pattern), then 12 s of the game of life. The shots that come
    /// back look like the camera's first one, and share its frame with the busy last shot taking
    /// the budget; every frame is still inside a shot, and the frame count is the same.
    #[cfg(target_os = "linux")]
    #[test]
    fn shots_sampling_lets_look_alike_shots_share_a_frame() {
        let path = repo().join("tests/clips/look-alike-edit.mp4");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let cancel = AtomicBool::new(false);
        let (shots, activity, looks_like) =
            detect_shots_with_activity(&path, &cancel).expect("shots");
        assert_eq!(shots.shots.len(), 9, "{shots:?}");
        assert_eq!(
            looks_like,
            vec![
                None,
                None,
                Some(0),
                Some(1),
                Some(0),
                Some(1),
                Some(0),
                Some(1),
                None
            ]
        );
        let alone: Vec<f64> = shot_times_with_cues(&shots, Some(&activity), &[], duration, &[])
            .iter()
            .map(|(t, _)| *t)
            .collect();
        let shared: Vec<f64> =
            shot_times_with_cues(&shots, Some(&activity), &looks_like, duration, &[])
                .iter()
                .map(|(t, _)| *t)
                .collect();
        eprintln!("alone {alone:.2?}\nshared {shared:.2?}");
        assert_eq!(shared.len(), alone.len());
        let life = |times: &[f64]| times.iter().filter(|t| **t > 12.1).count();
        assert!(life(&shared) > life(&alone), "{shared:?}");
        // The first shot of each camera keeps its frame.
        for shot in &shots.shots[..2] {
            assert!(shared.iter().any(|t| *t > shot.start_s && *t < shot.end_s));
        }
        let sampled = sample_clip(
            &path,
            &clip,
            duration,
            FrameSampling::Shots,
            &[],
            &cancel,
            |_, _| {},
        )
        .expect("frames")
        .expect("not cancelled");
        assert_eq!(sampled.looks_like, looks_like);
        assert_eq!(sampled.frames.len(), shared.len());
    }

    /// `tests/clips/stitched.mp4`: 12 s of the slowly turning Earth (the last 4 s held), then 8 s
    /// of fractal zoom and 8 s of the game of life. With shots sampling, the two busy parts get
    /// more of the budget than by length alone, and the Earth less; the frame count does not drop.
    #[cfg(target_os = "linux")]
    #[test]
    fn shots_sampling_gives_busy_shots_more_frames() {
        let path = repo().join("tests/clips/stitched.mp4");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let cancel = AtomicBool::new(false);
        let (shots, activity, looks_like) =
            detect_shots_with_activity(&path, &cancel).expect("shots");
        assert_eq!(activity.len(), shots.shots.len());
        // The Earth, the fractal and the game of life look like nothing else.
        assert_eq!(looks_like, vec![None; shots.shots.len()]);
        let by_length = crate::describe::shot_times(&shots, duration);
        let by_activity: Vec<f64> =
            shot_times_with_cues(&shots, Some(&activity), &looks_like, duration, &[])
                .iter()
                .map(|(t, _)| *t)
                .collect();
        let earth = |times: &[f64]| times.iter().filter(|t| **t < 12.0).count();
        assert!(by_activity.len() >= by_length.len());
        assert!(earth(&by_activity) < earth(&by_length), "{by_activity:?}");
        assert!(earth(&by_activity) >= 1);
        // What describe sends is the same plan.
        let sampled = sample_clip(
            &path,
            &clip,
            duration,
            FrameSampling::Shots,
            &[],
            &cancel,
            |_, _| {},
        )
        .expect("frames")
        .expect("not cancelled");
        assert_eq!(sampled.frames.len(), by_activity.len());
    }

    /// `tests/clips/shots-edit.mp4`: 3 s of test pattern dissolving into a fractal from 2 to 3 s,
    /// cut to a green cell pattern at 5 s and to colour bars at 7 s, 10 s in all. Made with
    /// FFmpeg: `testsrc2`, `mandelbrot`, `life`, `rgbtestsrc` joined by `xfade` and `concat`.
    #[cfg(target_os = "linux")]
    #[test]
    fn detect_shots_finds_the_cuts_and_the_dissolve_of_an_edit() {
        use crate::shots::TransitionKind;
        let shots = detect_shots(
            &repo().join("tests/clips/shots-edit.mp4"),
            &AtomicBool::new(false),
        )
        .expect("shots");
        let t0 = shots.shots[0].start_s;
        let kinds: Vec<_> = shots.transitions.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            [
                TransitionKind::Dissolve,
                TransitionKind::Cut,
                TransitionKind::Cut
            ],
            "{shots:?}"
        );
        let [dissolve, first_cut, second_cut] = shots.transitions[..] else {
            panic!("{shots:?}");
        };
        assert!(
            (2.0..=2.5).contains(&(dissolve.start_s - t0)),
            "{dissolve:?}"
        );
        assert!((2.9..=3.2).contains(&(dissolve.end_s - t0)), "{dissolve:?}");
        assert!((first_cut.start_s - t0 - 5.0).abs() < 0.04, "{first_cut:?}");
        assert!(
            (second_cut.start_s - t0 - 7.0).abs() < 0.04,
            "{second_cut:?}"
        );
        assert_eq!(shots.shots.len(), 4);
        assert!((shots.shots[3].end_s - t0 - 10.0).abs() < 0.2, "{shots:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detect_shots_reads_the_ci_clips() {
        for clip in ci_clips() {
            let shots = detect_shots(&clip, &AtomicBool::new(false)).expect("shots");
            assert!(!shots.shots.is_empty(), "{}", clip.display());
            let duration = clip_duration_s(&clip).expect("duration");
            let end = shots.shots.last().expect("a shot").end_s;
            assert!(
                (end - duration).abs() < 1.0,
                "{}: {end} vs {duration}",
                clip.display()
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detect_shots_can_be_cancelled_and_reports_a_missing_file() {
        let clip = repo().join("tests/clips/shots-edit.mp4");
        assert_eq!(
            detect_shots(&clip, &AtomicBool::new(true)),
            Err(Error::Cancelled)
        );
        assert!(matches!(
            detect_shots(
                &repo().join("tests/clips/missing.mp4"),
                &AtomicBool::new(false)
            ),
            Err(Error::Unreadable(_))
        ));
    }

    /// A file with sound only never feeds the sink and so never ends: it must fail, not hang.
    #[cfg(target_os = "linux")]
    #[test]
    fn detect_shots_refuses_a_file_without_video() {
        // One second of 8-bit silence at 8 kHz as a WAV file.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 8000).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for field in [1u16, 1] {
            wav.extend_from_slice(&field.to_le_bytes());
        }
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&[128u8; 8000]);
        let path =
            std::env::temp_dir().join(format!("clipscribe-silence-{}.wav", std::process::id()));
        std::fs::write(&path, wav).expect("write");
        let started = std::time::Instant::now();
        let result = detect_shots(&path, &AtomicBool::new(false));
        let _ = std::fs::remove_file(&path);
        assert!(matches!(result, Err(Error::Unreadable(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[cfg(target_os = "linux")]
    use crate::test_cue as cue_at;

    /// Lines of speech with pauses between them, every `period` seconds: speech for
    /// `period - pause`, then `pause` of silence.
    #[cfg(target_os = "linux")]
    fn speech(duration: f64, period: f64, pause: f64) -> Vec<Cue> {
        (0..)
            .map(|i| i as f64 * period)
            .take_while(|start| start + period - pause < duration)
            .map(|start| cue_at(start, start + period - pause))
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn subtitles_move_key_frames_into_their_pauses_within_the_same_budget() {
        let path = repo().join("tests/clips/file_example_MP4_480_1_5MG.mp4");
        let clip = Clip::open(&path, Duration::from_secs(20)).expect("opens");
        let duration = clip.duration_s().expect("duration");
        let cancel = AtomicBool::new(false);
        let run = |cues: &[Cue]| {
            clip.sample_with_fingerprints(
                duration,
                FrameSampling::KeyFrames,
                cues,
                &cancel,
                |_, _| {},
            )
            .expect("frames")
            .expect("not cancelled")
        };
        let plain = run(&[]);
        // No subtitles: exactly what `sample` gives, as before.
        let before: Vec<f64> = clip
            .sample(duration, FrameSampling::KeyFrames, &cancel, |_, _| {})
            .expect("frames")
            .expect("not cancelled")
            .iter()
            .map(|f| f.time_s)
            .collect();
        let plain_times: Vec<f64> = plain.frames.iter().map(|f| f.time_s).collect();
        assert_eq!(plain_times, before);
        assert!(plain.cue_moments.iter().all(Option::is_none));
        // A 1.2 s pause every 6 s.
        let cues = speech(duration, 6.0, 1.2);
        let pauses: Vec<(f64, f64)> = cues
            .windows(2)
            .map(|w| (w[0].end.as_secs_f64(), w[1].start.as_secs_f64()))
            .collect();
        let with = run(&cues);
        let times: Vec<f64> = with.frames.iter().map(|f| f.time_s).collect();
        assert_eq!(with.frames.len(), plain.frames.len());
        assert_eq!(with.cue_moments.len(), with.frames.len());
        // Every pause has a frame in it or right after it (within 0.5 s of its end).
        for (from, to) in &pauses {
            assert!(
                times.iter().any(|t| *t >= from - 0.05 && *t <= to + 0.5),
                "no frame in the pause {from:.2}–{to:.2}: {times:.2?}"
            );
        }
        assert!(with.cue_moments.contains(&Some(CueMoment::Pause)));
    }

    fn jpeg_frame(time_s: f64, image: image::RgbImage) -> Frame {
        Frame {
            time_s,
            jpeg: to_jpeg(image).expect("jpeg"),
        }
    }

    #[test]
    fn black_and_solid_frames_are_blank() {
        let black = jpeg_frame(0.0, image::RgbImage::new(64, 36));
        let grey = jpeg_frame(
            2.0,
            image::RgbImage::from_pixel(64, 36, image::Rgb([90, 90, 90])),
        );
        assert!(all_blank(&[black.clone(), grey]));
        assert!(all_blank(&[black]));
        assert!(!all_blank(&[]), "no frames is unreadable, not blank");
    }

    #[test]
    fn one_frame_with_a_picture_makes_the_clip_not_blank() {
        let black = jpeg_frame(0.0, image::RgbImage::new(64, 36));
        // A dark scene: nearly black, with one dim shape in it.
        let mut dark = image::RgbImage::new(64, 36);
        for (x, y, p) in dark.enumerate_pixels_mut() {
            if (20..40).contains(&x) && (10..26).contains(&y) {
                *p = image::Rgb([40, 40, 40]);
            }
        }
        assert!(!all_blank(&[black.clone(), jpeg_frame(2.0, dark)]));
        let not_a_jpeg = Frame {
            time_s: 4.0,
            jpeg: b"not a jpeg".to_vec(),
        };
        assert!(!all_blank(&[black, not_a_jpeg]));
    }

    #[test]
    fn an_empty_file_is_unreadable() {
        let dir = std::env::temp_dir().join(format!("clipscribe-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let empty = dir.join("empty.mp4");
        std::fs::write(&empty, b"").expect("write");
        assert!(Clip::open(&empty, OPEN_TIMEOUT).is_err());
        assert_eq!(clip_duration_s(&empty), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real footage is never taken for a blank clip.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_ci_clip_is_blank() {
        for path in ci_clips() {
            let clip = Clip::open(&path, OPEN_TIMEOUT).expect("open");
            let duration = clip.duration_s().expect("duration");
            let frames = clip
                .sample(
                    duration,
                    FrameSampling::KeyFrames,
                    &AtomicBool::new(false),
                    |_, _| {},
                )
                .expect("sample")
                .expect("not cancelled");
            assert!(!all_blank(&frames), "{}", path.display());
        }
    }

    /// A damaged clip (here: cut off halfway, as an interrupted download or copy leaves it)
    /// gives the frames it still has, or a reason it is unreadable: never a hang or a panic.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_clip_cut_off_halfway_gives_its_frames_or_a_reason() {
        let dir = std::env::temp_dir().join(format!("clipscribe-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        for path in ci_clips() {
            let bytes = std::fs::read(&path).expect("read");
            let cut = dir.join(path.file_name().expect("name"));
            std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write");
            let started = std::time::Instant::now();
            match Clip::open(&cut, OPEN_TIMEOUT) {
                Err(reason) => assert!(!reason.is_empty()),
                Ok(clip) => {
                    let duration = clip.duration_s().unwrap_or(10.0);
                    match clip.sample(
                        duration,
                        FrameSampling::KeyFrames,
                        &AtomicBool::new(false),
                        |_, _| {},
                    ) {
                        Ok(frames) => assert!(frames.is_some(), "not cancelled"),
                        Err(reason) => assert!(!reason.is_empty()),
                    }
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "{}: {:?}",
                cut.display(),
                started.elapsed()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
