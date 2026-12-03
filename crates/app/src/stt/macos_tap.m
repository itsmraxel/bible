// Native macOS 14.2+ CoreAudio Process Tap for clean system audio capture
// (Zoom, Google Meet in browsers, WhatsApp, OBS, DAWs) with zero third-party
// virtual audio driver.

#import <CoreAudio/AudioHardware.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#import <CoreFoundation/CoreFoundation.h>
#import <Foundation/Foundation.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*bible_tap_callback_t)(
    void *user_data,
    const float *samples,
    uint32_t sample_count,
    uint32_t sample_rate
);

typedef struct BibleMacOsTap {
    AudioObjectID tap_id;
    AudioObjectID aggregate_id;
    AudioDeviceIOProcID io_proc_id;
    uint32_t sample_rate;
    bible_tap_callback_t callback;
    void *user_data;
} BibleMacOsTap;

static OSStatus bible_tap_io_proc(
    AudioObjectID inDevice,
    const AudioTimeStamp *inNow,
    const AudioBufferList *inInputData,
    const AudioTimeStamp *inInputTime,
    AudioBufferList *outOutputData,
    const AudioTimeStamp *inOutputTime,
    void *inClientData
) {
    (void)inDevice;
    (void)inNow;
    (void)inInputTime;
    (void)outOutputData;
    (void)inOutputTime;

    BibleMacOsTap *tap = (BibleMacOsTap *)inClientData;
    if (!tap || !tap->callback || !inInputData || inInputData->mNumberBuffers == 0) {
        return kAudioHardwareNoError;
    }

    // Mix all non-empty float input buffers down to mono without heap allocations.
    // CoreAudio IO buffers are typically 256-2048 frames; process in fixed stack chunks.
    float mono_buf[2048];
    const uint32_t num_buffers = inInputData->mNumberBuffers;

    // Fast path: single mono float buffer.
    if (num_buffers == 1) {
        const AudioBuffer *buf = &inInputData->mBuffers[0];
        if (buf->mData && buf->mDataByteSize > 0) {
            const float *src = (const float *)buf->mData;
            const uint32_t channels = buf->mNumberChannels > 0 ? buf->mNumberChannels : 1;
            const uint32_t total_floats = buf->mDataByteSize / (uint32_t)sizeof(float);
            const uint32_t total_frames = total_floats / channels;
            if (channels == 1) {
                tap->callback(tap->user_data, src, total_frames, tap->sample_rate);
            } else {
                const float inv = 1.0f / (float)channels;
                uint32_t offset = 0;
                while (offset < total_frames) {
                    uint32_t chunk = total_frames - offset;
                    if (chunk > 2048) chunk = 2048;
                    for (uint32_t i = 0; i < chunk; i++) {
                        float sum = 0.0f;
                        const uint32_t base = (offset + i) * channels;
                        for (uint32_t c = 0; c < channels; c++) {
                            sum += src[base + c];
                        }
                        mono_buf[i] = sum * inv;
                    }
                    tap->callback(tap->user_data, mono_buf, chunk, tap->sample_rate);
                    offset += chunk;
                }
            }
        }
        return kAudioHardwareNoError;
    }

    // Multi-buffer (non-interleaved) path: average corresponding frames across buffers.
    uint32_t total_frames = 0;
    uint32_t active_channels = 0;
    for (uint32_t b = 0; b < num_buffers; b++) {
        const AudioBuffer *buf = &inInputData->mBuffers[b];
        if (buf->mData && buf->mDataByteSize > 0) {
            uint32_t ch = buf->mNumberChannels > 0 ? buf->mNumberChannels : 1;
            uint32_t frames = (buf->mDataByteSize / (uint32_t)sizeof(float)) / ch;
            if (total_frames == 0 || frames < total_frames) {
                total_frames = frames;
            }
            active_channels += ch;
        }
    }
    if (total_frames == 0 || active_channels == 0) {
        return kAudioHardwareNoError;
    }

    const float inv = 1.0f / (float)active_channels;
    uint32_t offset = 0;
    while (offset < total_frames) {
        uint32_t chunk = total_frames - offset;
        if (chunk > 2048) chunk = 2048;
        memset(mono_buf, 0, chunk * sizeof(float));
        for (uint32_t b = 0; b < num_buffers; b++) {
            const AudioBuffer *buf = &inInputData->mBuffers[b];
            if (!buf->mData || buf->mDataByteSize == 0) continue;
            const float *src = (const float *)buf->mData;
            uint32_t ch = buf->mNumberChannels > 0 ? buf->mNumberChannels : 1;
            for (uint32_t i = 0; i < chunk; i++) {
                const uint32_t base = (offset + i) * ch;
                for (uint32_t c = 0; c < ch; c++) {
                    mono_buf[i] += src[base + c];
                }
            }
        }
        for (uint32_t i = 0; i < chunk; i++) {
            mono_buf[i] *= inv;
        }
        tap->callback(tap->user_data, mono_buf, chunk, tap->sample_rate);
        offset += chunk;
    }

    return kAudioHardwareNoError;
}

static void write_err(char *err_buf, size_t err_len, const char *msg) {
    if (err_buf && err_len > 0) {
        strlcpy(err_buf, msg, err_len);
    }
}

int bible_macos_tap_supported(void) {
    if (@available(macOS 14.2, *)) {
        return 1;
    }
    return 0;
}

BibleMacOsTap *bible_macos_tap_start(
    bible_tap_callback_t callback,
    void *user_data,
    uint32_t *out_sample_rate,
    char *err_buf,
    size_t err_len
) {
    @autoreleasepool {
        if (@available(macOS 14.2, *)) {
            CATapDescription *desc = [[CATapDescription alloc] initMonoGlobalTapButExcludeProcesses:@[]];
            if (!desc) {
                write_err(err_buf, err_len, "Could not create CoreAudio CATapDescription.");
                return NULL;
            }
            desc.name = @"Bible System Audio";
            desc.muteBehavior = CATapUnmuted;
            desc.privateTap = YES;

            AudioObjectID tap_id = kAudioObjectUnknown;
            OSStatus status = AudioHardwareCreateProcessTap(desc, &tap_id);
            if (status != kAudioHardwareNoError || tap_id == kAudioObjectUnknown) {
                NSString *msg = [NSString stringWithFormat:
                    @"macOS System Audio Tap failed (OSStatus %d). Grant System Audio Recording permission in System Settings › Privacy & Security › Screen & System Audio Recording.",
                    (int)status];
                write_err(err_buf, err_len, msg.UTF8String);
                return NULL;
            }

            // Read tap UID to bind it to a private CoreAudio aggregate device.
            CFStringRef tap_uid_cf = NULL;
            UInt32 uid_size = sizeof(CFStringRef);
            AudioObjectPropertyAddress uid_addr = {
                kAudioTapPropertyUID,
                kAudioObjectPropertyScopeGlobal,
                0 /* kAudioObjectPropertyElementMain */
            };
            status = AudioObjectGetPropertyData(tap_id, &uid_addr, 0, NULL, &uid_size, &tap_uid_cf);
            if (status != kAudioHardwareNoError || !tap_uid_cf) {
                AudioHardwareDestroyProcessTap(tap_id);
                write_err(err_buf, err_len, "Could not read CoreAudio tap UID.");
                return NULL;
            }
            NSString *tap_uid = (__bridge_transfer NSString *)tap_uid_cf;

            // Read tap stream format to discover its sample rate (typically 48 kHz).
            AudioStreamBasicDescription tap_fmt;
            memset(&tap_fmt, 0, sizeof(tap_fmt));
            UInt32 fmt_size = sizeof(tap_fmt);
            AudioObjectPropertyAddress fmt_addr = {
                kAudioTapPropertyFormat,
                kAudioObjectPropertyScopeGlobal,
                0 /* kAudioObjectPropertyElementMain */
            };
            uint32_t sample_rate = 48000;
            if (AudioObjectGetPropertyData(tap_id, &fmt_addr, 0, NULL, &fmt_size, &tap_fmt) == kAudioHardwareNoError
                && tap_fmt.mSampleRate >= 8000.0) {
                sample_rate = (uint32_t)(tap_fmt.mSampleRate + 0.5);
            }

            NSString *agg_uid = [NSString stringWithFormat:@"dev.bible-rs.tap.%@", [[NSUUID UUID] UUIDString]];
            NSDictionary *sub_tap = @{
                @kAudioSubTapUIDKey: tap_uid,
                @kAudioSubTapDriftCompensationKey: @YES,
            };
            NSDictionary *agg_desc = @{
                @kAudioAggregateDeviceNameKey: @"Bible System Audio Tap",
                @kAudioAggregateDeviceUIDKey: agg_uid,
                @kAudioAggregateDeviceIsPrivateKey: @YES,
                @kAudioAggregateDeviceTapAutoStartKey: @YES,
                @kAudioAggregateDeviceTapListKey: @[sub_tap],
            };

            AudioObjectID agg_id = kAudioObjectUnknown;
            status = AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)agg_desc, &agg_id);
            if (status != kAudioHardwareNoError || agg_id == kAudioObjectUnknown) {
                AudioHardwareDestroyProcessTap(tap_id);
                NSString *msg = [NSString stringWithFormat:
                    @"Could not create CoreAudio aggregate tap device (OSStatus %d).", (int)status];
                write_err(err_buf, err_len, msg.UTF8String);
                return NULL;
            }

            // Confirm aggregate nominal sample rate if exposed.
            Float64 nominal_rate = 0.0;
            UInt32 rate_size = sizeof(nominal_rate);
            AudioObjectPropertyAddress rate_addr = {
                kAudioDevicePropertyNominalSampleRate,
                kAudioObjectPropertyScopeGlobal,
                0 /* kAudioObjectPropertyElementMain */
            };
            if (AudioObjectGetPropertyData(agg_id, &rate_addr, 0, NULL, &rate_size, &nominal_rate) == kAudioHardwareNoError
                && nominal_rate >= 8000.0) {
                sample_rate = (uint32_t)(nominal_rate + 0.5);
            }

            BibleMacOsTap *tap = (BibleMacOsTap *)calloc(1, sizeof(BibleMacOsTap));
            if (!tap) {
                AudioHardwareDestroyAggregateDevice(agg_id);
                AudioHardwareDestroyProcessTap(tap_id);
                write_err(err_buf, err_len, "Out of memory allocating macOS tap.");
                return NULL;
            }
            tap->tap_id = tap_id;
            tap->aggregate_id = agg_id;
            tap->sample_rate = sample_rate;
            tap->callback = callback;
            tap->user_data = user_data;

            status = AudioDeviceCreateIOProcID(agg_id, bible_tap_io_proc, tap, &tap->io_proc_id);
            if (status != kAudioHardwareNoError) {
                AudioHardwareDestroyAggregateDevice(agg_id);
                AudioHardwareDestroyProcessTap(tap_id);
                free(tap);
                NSString *msg = [NSString stringWithFormat:
                    @"Could not attach CoreAudio IO proc to tap device (OSStatus %d).", (int)status];
                write_err(err_buf, err_len, msg.UTF8String);
                return NULL;
            }

            status = AudioDeviceStart(agg_id, tap->io_proc_id);
            if (status != kAudioHardwareNoError) {
                AudioDeviceDestroyIOProcID(agg_id, tap->io_proc_id);
                AudioHardwareDestroyAggregateDevice(agg_id);
                AudioHardwareDestroyProcessTap(tap_id);
                free(tap);
                NSString *msg = [NSString stringWithFormat:
                    @"Could not start CoreAudio system tap stream (OSStatus %d). Check System Audio Recording permission.",
                    (int)status];
                write_err(err_buf, err_len, msg.UTF8String);
                return NULL;
            }

            if (out_sample_rate) {
                *out_sample_rate = sample_rate;
            }
            return tap;
        } else {
            write_err(err_buf, err_len, "Native macOS System Audio capture requires macOS 14.2 (Sonoma) or newer.");
            return NULL;
        }
    }
}

void bible_macos_tap_stop(BibleMacOsTap *tap) {
    if (!tap) return;
    if (tap->aggregate_id != kAudioObjectUnknown && tap->io_proc_id) {
        AudioDeviceStop(tap->aggregate_id, tap->io_proc_id);
        AudioDeviceDestroyIOProcID(tap->aggregate_id, tap->io_proc_id);
    }
    if (tap->aggregate_id != kAudioObjectUnknown) {
        AudioHardwareDestroyAggregateDevice(tap->aggregate_id);
    }
    if (@available(macOS 14.2, *)) {
        if (tap->tap_id != kAudioObjectUnknown) {
            AudioHardwareDestroyProcessTap(tap->tap_id);
        }
    }
    free(tap);
}
