use serde_json::{json, Value};

pub const DEFAULT_MAX_STREAMING_BITRATE: u64 = 120_000_000;
pub const MUSIC_STREAMING_TRANSCODING_BITRATE: u64 = 320_000;

pub const DESKTOP_VIDEO_CONTAINERS: &str =
    "mkv,mp4,m4v,mov,webm,ts,m2ts,avi,ogg,flac,mp3";
pub const DESKTOP_AUDIO_CONTAINERS: &str =
    "ogg,flac,mp3,aac,opus,wav,m4a,ac3,eac3,dts,truehd";
pub const DESKTOP_VIDEO_CODECS: &str =
    "h264,hevc,h265,av1,vp9,vp8,mpeg2video,mpeg4,vc1";
pub const DESKTOP_AUDIO_CODECS: &str =
    "aac,ac3,eac3,dts,dca,truehd,flac,opus,vorbis,mp3,pcm,lpcm";
pub const DESKTOP_SUBTITLE_FORMATS: &[&str] = &[
    "ass", "ssa", "srt", "subrip", "vtt", "webvtt", "pgs", "pgssub", "dvdsub",
];

/// Builds a Jellyfin `DeviceProfile` declaring full Direct Play support for desktop `libmpv`
/// with an HLS H.264/AAC TS transcoding fallback if the server must transcode.
pub fn build_desktop_mpv_device_profile() -> Value {
    build_desktop_mpv_device_profile_with_bitrate(DEFAULT_MAX_STREAMING_BITRATE)
}

pub fn build_desktop_mpv_device_profile_with_bitrate(max_streaming_bitrate: u64) -> Value {
    let mut subtitle_profiles = Vec::with_capacity(DESKTOP_SUBTITLE_FORMATS.len() * 2);
    for format in DESKTOP_SUBTITLE_FORMATS {
        subtitle_profiles.push(json!({
            "Format": format,
            "Method": "External",
        }));
        subtitle_profiles.push(json!({
            "Format": format,
            "Method": "Embed",
        }));
    }

    json!({
        "Name": "JellyX Desktop (libmpv)",
        "MaxStreamingBitrate": max_streaming_bitrate,
        "MaxStaticBitrate": max_streaming_bitrate,
        "MusicStreamingTranscodingBitrate": MUSIC_STREAMING_TRANSCODING_BITRATE,
        "DirectPlayProfiles": [
            {
                "Container": DESKTOP_VIDEO_CONTAINERS,
                "Type": "Video",
                "VideoCodec": DESKTOP_VIDEO_CODECS,
                "AudioCodec": DESKTOP_AUDIO_CODECS,
            },
            {
                "Container": DESKTOP_AUDIO_CONTAINERS,
                "Type": "Audio",
            }
        ],
        "TranscodingProfiles": [
            {
                "Container": "ts",
                "Type": "Video",
                "VideoCodec": "h264",
                "AudioCodec": "aac",
                "Protocol": "hls",
                "EstimateContentLength": false,
                "EnableMpegtsM2TsMode": false,
                "TranscodeSeekInfo": "Auto",
                "CopyTimestamps": true,
                "Context": "Streaming",
                "EnableSubtitlesInManifest": false,
                "MinSegments": 1,
                "SegmentLength": 3,
                "BreakOnNonKeyFrames": true,
                "AllowVideoStreamCopy": true,
                "AllowAudioStreamCopy": true,
                "Conditions": [],
            }
        ],
        "ContainerProfiles": [],
        "CodecProfiles": [],
        "SubtitleProfiles": subtitle_profiles,
    })
}
