// macOS ScreenCaptureKit + VideoToolbox + CoreAudio bridge (Objective-C ARC).
// Built with: clang -fobjc-arc -arch <arm64|x86_64> -mmacosx-version-min=12.3
// Linked with: -Wl,-weak_framework,ScreenCaptureKit (strictly weak-linked).
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <dlfcn.h>
#import <os/lock.h>

enum {
    W2W_CAP_SCK = 1u << 0, W2W_CAP_VT_H264_ENC = 1u << 1, W2W_CAP_VT_HEVC_ENC = 1u << 2,
    W2W_CAP_VT_H264_DEC = 1u << 3, W2W_CAP_VT_HEVC_DEC = 1u << 4,
    W2W_CAP_AUDIO_CAP_13 = 1u << 5, W2W_CAP_PROC_TAP_14_2 = 1u << 6, W2W_CAP_AUDIO_OUT = 1u << 7,
};

typedef struct { int16_t *buf; size_t cap, head, tail, len; } W2wPcmRing;

static bool w2w_ring_init(W2wPcmRing *r, size_t cap) {
    memset(r, 0, sizeof(*r));
    r->buf = (int16_t *)calloc(cap, sizeof(int16_t));
    r->cap = r->buf ? cap : 0;
    return r->buf != NULL;
}
static void w2w_ring_free(W2wPcmRing *r) { free(r->buf); memset(r, 0, sizeof(*r)); }

static void w2w_ring_push(W2wPcmRing *r, const int16_t *src, size_t count) {
    if (!r->buf || r->cap == 0 || count == 0) return;
    if (count >= r->cap) {
        src += count - r->cap; count = r->cap; r->head = r->tail = r->len = 0;
    } else if (r->len + count > r->cap) {
        size_t drop = (r->len + count) - r->cap;
        r->head = (r->head + drop) % r->cap; r->len -= drop;
    }
    size_t first = (r->cap - r->tail < count) ? (r->cap - r->tail) : count;
    memcpy(r->buf + r->tail, src, first * sizeof(int16_t));
    if (count > first) memcpy(r->buf, src + first, (count - first) * sizeof(int16_t));
    r->tail = (r->tail + count) % r->cap; r->len += count;
}

static size_t w2w_ring_pop(W2wPcmRing *r, int16_t *dst, size_t count) {
    if (!r->buf || r->len == 0 || count == 0) return 0;
    size_t n = count < r->len ? count : r->len;
    size_t first = (r->cap - r->head < n) ? (r->cap - r->head) : n;
    if (dst) { memcpy(dst, r->buf + r->head, first * sizeof(int16_t)); if (n > first) memcpy(dst + first, r->buf, (n - first) * sizeof(int16_t)); }
    r->head = (r->head + n) % r->cap; r->len -= n;
    return n;
}
static inline int16_t w2w_f32_to_i16(float s) { return s >= 1.0f ? 32767 : (s <= -1.0f ? -32767 : (int16_t)(s * 32767.0f)); }
static bool w2w_has_default_audio_output(void) {
    AudioDeviceID dev = kAudioObjectUnknown; UInt32 sz = sizeof(dev);
    AudioObjectPropertyAddress addr = { kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
    return AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &sz, &dev) == noErr && dev != kAudioObjectUnknown;
}

void w2w_macos_probe_caps(uint32_t *out_flags) {
    uint32_t flags = 0;
    if (@available(macOS 12.3, *)) {
        if (NSClassFromString(@"SCShareableContent") != nil) flags |= W2W_CAP_SCK;
    }
    CFArrayRef list = NULL;
    if (VTCopyVideoEncoderList(NULL, &list) == noErr && list != NULL) {
        for (CFIndex i = 0, n = CFArrayGetCount(list); i < n; i++) {
            CFDictionaryRef d = (CFDictionaryRef)CFArrayGetValueAtIndex(list, i);
            CFBooleanRef hw = d ? (CFBooleanRef)CFDictionaryGetValue(d, kVTVideoEncoderList_IsHardwareAccelerated) : NULL;
            if (!hw || !CFBooleanGetValue(hw)) continue;
            CFNumberRef cn = (CFNumberRef)CFDictionaryGetValue(d, kVTVideoEncoderList_CodecType);
            int32_t c = 0;
            if (cn && CFNumberGetValue(cn, kCFNumberSInt32Type, &c)) {
                if ((CMVideoCodecType)c == kCMVideoCodecType_H264) flags |= W2W_CAP_VT_H264_ENC;
                else if ((CMVideoCodecType)c == kCMVideoCodecType_HEVC) flags |= W2W_CAP_VT_HEVC_ENC;
            }
        }
        CFRelease(list);
    }
    if (VTIsHardwareDecodeSupported(kCMVideoCodecType_H264)) flags |= W2W_CAP_VT_H264_DEC;
    if (VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)) flags |= W2W_CAP_VT_HEVC_DEC;
    if (@available(macOS 13.0, *)) {
        Class cls = NSClassFromString(@"SCStreamConfiguration");
        if (cls && [cls instancesRespondToSelector:@selector(setCapturesAudio:)]) flags |= W2W_CAP_AUDIO_CAP_13;
    }
    if (dlsym(RTLD_DEFAULT, "AudioHardwareCreateProcessTap") != NULL) flags |= W2W_CAP_PROC_TAP_14_2;
    if (w2w_has_default_audio_output()) flags |= W2W_CAP_AUDIO_OUT;
    if (out_flags) *out_flags = flags;
}

void w2w_macos_display_metrics(uint32_t *out_w, uint32_t *out_h, uint32_t *out_hz) {
    uint32_t w = 1920, h = 1080, hz = 60;
    CGDirectDisplayID disp = CGMainDisplayID();
    if (disp != 0) {
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(disp);
        if (mode) {
            size_t pw = CGDisplayModeGetPixelWidth(mode), ph = CGDisplayModeGetPixelHeight(mode);
            double rate = CGDisplayModeGetRefreshRate(mode);
            if (pw >= 320 && ph >= 240) { w = (uint32_t)pw; h = (uint32_t)ph; }
            if (rate >= 24.0 && rate <= 480.0) hz = (uint32_t)(rate + 0.5);
            CGDisplayModeRelease(mode);
        } else {
            size_t lw = CGDisplayPixelsWide(disp), lh = CGDisplayPixelsHigh(disp);
            if (lw >= 320 && lh >= 240) { w = (uint32_t)lw; h = (uint32_t)lh; }
        }
    }
    if (out_w) *out_w = w;
    if (out_h) *out_h = h;
    if (out_hz) *out_hz = hz;
}

API_AVAILABLE(macos(12.3))
@interface W2wSckSession : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    os_unfair_lock _frameLock, _audioLock;
    uint8_t *_rgbaBuf;
    size_t _rgbaCap;
    uint32_t _width, _height;
    uint64_t _frameSeq;
    W2wPcmRing _audioRing;
    int32_t _stopped;
    BOOL _audioOnly;
}
@property (nonatomic, strong) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t videoQueue, audioQueue;
- (void)stopAndWait;
@end

API_AVAILABLE(macos(12.3))
@implementation W2wSckSession
- (instancetype)initWithAudioOnly:(BOOL)audioOnly {
    if ((self = [super init])) {
        _frameLock = OS_UNFAIR_LOCK_INIT; _audioLock = OS_UNFAIR_LOCK_INIT; _audioOnly = audioOnly;
        w2w_ring_init(&_audioRing, 48000 * 2 / 4);
    }
    return self;
}
- (void)dealloc { free(_rgbaBuf); w2w_ring_free(&_audioRing); }
- (void)stopAndWait {
    SCStream *s = self.stream; self.stream = nil; _stopped = 1;
    if (!s) return;
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    [s stopCaptureWithCompletionHandler:^(NSError * _Nullable err) { (void)err; dispatch_semaphore_signal(sem); }];
    dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 500LL * NSEC_PER_MSEC));
}
- (void)ingestAudioBuffer:(CMSampleBufferRef)sb {
    CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sb);
    const AudioStreamBasicDescription *asbd = fmt ? CMAudioFormatDescriptionGetStreamBasicDescription(fmt) : NULL;
    CMItemCount frames = CMSampleBufferGetNumSamples(sb);
    if (!asbd || asbd->mChannelsPerFrame == 0 || frames <= 0) return;
    struct { AudioBufferList list; AudioBuffer extra[7]; } ablStorage;
    AudioBufferList *abl = &ablStorage.list;
    CMBlockBufferRef bb = NULL;
    if (CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, NULL, abl, sizeof(ablStorage), NULL, NULL,
            kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, &bb) != noErr ||
        abl->mNumberBuffers < 1 || !abl->mBuffers[0].mData) {
        if (bb) CFRelease(bb);
        return;
    }
    bool isFloat = (asbd->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
    bool planar = (asbd->mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0;
    uint32_t ch = asbd->mChannelsPerFrame;
    size_t elem = isFloat ? sizeof(float) : (asbd->mBitsPerChannel == 16 ? sizeof(int16_t) : 0);
    if (elem == 0) { if (bb) CFRelease(bb); return; }
    size_t stride = planar ? elem : (elem * ch);
    size_t total = (size_t)frames, maxF = abl->mBuffers[0].mDataByteSize / stride;
    if (total > maxF) total = maxF;
    const void *b0 = abl->mBuffers[0].mData;
    const void *b1 = (planar && abl->mNumberBuffers >= 2 && abl->mBuffers[1].mData) ? abl->mBuffers[1].mData : b0;
    int16_t tmp[1024];
    for (size_t pos = 0; pos < total; ) {
        size_t chunk = (total - pos) > 512 ? 512 : (total - pos);
        for (size_t i = 0; i < chunk; i++) {
            size_t idx = pos + i;
            if (isFloat) {
                const float *f0 = (const float *)b0, *f1 = (const float *)b1;
                tmp[i * 2] = w2w_f32_to_i16(planar ? f0[idx] : f0[idx * ch]);
                tmp[i * 2 + 1] = w2w_f32_to_i16(planar ? f1[idx] : f0[idx * ch + (ch > 1 ? 1 : 0)]);
            } else {
                const int16_t *s0 = (const int16_t *)b0, *s1 = (const int16_t *)b1;
                tmp[i * 2] = planar ? s0[idx] : s0[idx * ch];
                tmp[i * 2 + 1] = planar ? s1[idx] : s0[idx * ch + (ch > 1 ? 1 : 0)];
            }
        }
        os_unfair_lock_lock(&_audioLock);
        w2w_ring_push(&_audioRing, tmp, chunk * 2);
        os_unfair_lock_unlock(&_audioLock);
        pos += chunk;
    }
    if (bb) CFRelease(bb);
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sb ofType:(SCStreamOutputType)type {
    (void)stream;
    if (!CMSampleBufferIsValid(sb)) return;
    if (type == SCStreamOutputTypeScreen) {
        if (_audioOnly) return;
        CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sb);
        if (!pb || CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return;
        size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb), bpr = CVPixelBufferGetBytesPerRow(pb);
        const uint8_t *base = (const uint8_t *)CVPixelBufferGetBaseAddress(pb);
        if (base && w > 0 && h > 0 && bpr >= w * 4) {
            size_t need = w * h * 4;
            os_unfair_lock_lock(&_frameLock);
            if (need > _rgbaCap) {
                uint8_t *nb = (uint8_t *)realloc(_rgbaBuf, need);
                if (nb) { _rgbaBuf = nb; _rgbaCap = need; }
            }
            if (_rgbaBuf && _rgbaCap >= need) {
                for (size_t y = 0; y < h; y++) {
                    const uint8_t *sr = base + y * bpr;
                    uint8_t *dr = _rgbaBuf + y * w * 4;
                    for (size_t x = 0; x < w; x++) {
                        dr[x * 4 + 0] = sr[x * 4 + 2]; dr[x * 4 + 1] = sr[x * 4 + 1];
                        dr[x * 4 + 2] = sr[x * 4 + 0]; dr[x * 4 + 3] = 255;
                    }
                }
                _width = (uint32_t)w; _height = (uint32_t)h; _frameSeq++;
            }
            os_unfair_lock_unlock(&_frameLock);
        }
        CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    } else if (@available(macOS 13.0, *)) {
        if (type == SCStreamOutputTypeAudio) [self ingestAudioBuffer:sb];
    }
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error { (void)stream; (void)error; _stopped = 1; }
@end

static void *w2w_sck_create_impl(uint32_t max_fps, int32_t capture_audio, int32_t audio_only) {
    if (@available(macOS 12.3, *)) {
        if (NSClassFromString(@"SCShareableContent") == nil) return NULL;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block SCShareableContent *content = nil;
        __block NSError *scErr = nil;
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:YES
            completionHandler:^(SCShareableContent *c, NSError *e) { content = c; scErr = e; dispatch_semaphore_signal(sem); }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 3LL * NSEC_PER_SEC)) != 0 || !content || scErr) return NULL;
        CGDirectDisplayID mainId = CGMainDisplayID();
        SCDisplay *target = content.displays.firstObject;
        for (SCDisplay *d in content.displays) { if (d.displayID == mainId) { target = d; break; } }
        if (!target) return NULL;
        uint32_t mw = 1920, mh = 1080, mhz = 60;
        w2w_macos_display_metrics(&mw, &mh, &mhz);
        uint32_t fps = max_fps > 0 ? max_fps : (mhz > 0 ? mhz : 60);
        if (fps > 120) fps = 120;
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:target excludingWindows:@[]];
        SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
        cfg.width = audio_only ? 160 : mw; cfg.height = audio_only ? 90 : mh;
        cfg.pixelFormat = kCVPixelFormatType_32BGRA; cfg.showsCursor = !audio_only;
        cfg.queueDepth = 3; cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)fps);
        BOOL wantAudio = NO;
        if (capture_audio) {
            if (@available(macOS 13.0, *)) {
                if ([cfg respondsToSelector:@selector(setCapturesAudio:)]) {
                    cfg.capturesAudio = YES; cfg.sampleRate = 48000; cfg.channelCount = 2; wantAudio = YES;
                }
                if ([cfg respondsToSelector:@selector(setExcludesCurrentProcessAudio:)]) cfg.excludesCurrentProcessAudio = YES;
            }
            if (audio_only && !wantAudio) return NULL;
        }
        W2wSckSession *session = [[W2wSckSession alloc] initWithAudioOnly:(audio_only != 0)];
        session.videoQueue = dispatch_queue_create("org.w2w.sck.video", DISPATCH_QUEUE_SERIAL);
        session.audioQueue = dispatch_queue_create("org.w2w.sck.audio", DISPATCH_QUEUE_SERIAL);
        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:session];
        NSError *err = nil;
        if (![stream addStreamOutput:session type:SCStreamOutputTypeScreen sampleHandlerQueue:session.videoQueue error:&err]) return NULL;
        if (wantAudio) {
            if (@available(macOS 13.0, *)) {
                NSError *aErr = nil;
                if (![stream addStreamOutput:session type:SCStreamOutputTypeAudio sampleHandlerQueue:session.audioQueue error:&aErr] && audio_only) return NULL;
            }
        }
        session.stream = stream;
        __block NSError *startErr = nil;
        [stream startCaptureWithCompletionHandler:^(NSError *e) { startErr = e; dispatch_semaphore_signal(sem); }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 3LL * NSEC_PER_SEC)) != 0 || startErr) {
            [session stopAndWait]; return NULL;
        }
        return (__bridge_retained void *)session;
    }
    return NULL;
}

void *w2w_macos_sck_create(uint32_t max_fps, int32_t capture_audio) { return w2w_sck_create_impl(max_fps, capture_audio, 0); }
void w2w_macos_sck_destroy(void *handle) { if (handle) { if (@available(macOS 12.3, *)) { W2wSckSession *s = (__bridge_transfer W2wSckSession *)handle; [s stopAndWait]; } } }
void *w2w_macos_audio_capture_create(void) { return w2w_sck_create_impl(1, 1, 1); }
void w2w_macos_audio_capture_destroy(void *handle) { w2w_macos_sck_destroy(handle); }

int32_t w2w_macos_sck_copy_latest_rgba(
    void *handle, uint64_t last_seq, uint8_t *out_buf, size_t out_cap,
    uint32_t *out_w, uint32_t *out_h, uint64_t *out_seq) {
    if (!handle) return -1;
    if (@available(macOS 12.3, *)) {
        W2wSckSession *s = (__bridge W2wSckSession *)handle;
        if (s->_stopped) return -1;
        os_unfair_lock_lock(&s->_frameLock);
        if (s->_frameSeq == 0 || (last_seq != 0 && s->_frameSeq == last_seq)) { os_unfair_lock_unlock(&s->_frameLock); return 0; }
        size_t need = (size_t)s->_width * (size_t)s->_height * 4;
        if (out_w) *out_w = s->_width;
        if (out_h) *out_h = s->_height;
        if (out_seq) *out_seq = s->_frameSeq;
        if (!out_buf || out_cap < need) { os_unfair_lock_unlock(&s->_frameLock); return -2; }
        memcpy(out_buf, s->_rgbaBuf, need);
        os_unfair_lock_unlock(&s->_frameLock);
        return 1;
    }
    return -1;
}

int32_t w2w_macos_audio_capture_read(void *handle, int16_t *out_pcm, size_t sample_count) {
    if (!handle || !out_pcm || sample_count == 0) return -1;
    if (@available(macOS 12.3, *)) {
        W2wSckSession *s = (__bridge W2wSckSession *)handle;
        if (s->_stopped) return -1;
        os_unfair_lock_lock(&s->_audioLock);
        int32_t res = 0;
        if (s->_audioRing.len >= sample_count) { w2w_ring_pop(&s->_audioRing, out_pcm, sample_count); res = 1; }
        os_unfair_lock_unlock(&s->_audioLock);
        return res;
    }
    return -1;
}

typedef struct {
    AudioComponentInstance unit; os_unfair_lock lock; W2wPcmRing ring; uint32_t channels; volatile int32_t muted;
} W2wAudioPlayer;

static OSStatus w2w_audio_render_cb(
    void *inRefCon, AudioUnitRenderActionFlags *ioActionFlags, const AudioTimeStamp *inTimeStamp,
    UInt32 inBusNumber, UInt32 inNumberFrames, AudioBufferList *ioData) {
    (void)ioActionFlags; (void)inTimeStamp; (void)inBusNumber;
    W2wAudioPlayer *p = (W2wAudioPlayer *)inRefCon;
    if (!ioData || ioData->mNumberBuffers == 0 || !ioData->mBuffers[0].mData) return noErr;
    int16_t *dst = (int16_t *)ioData->mBuffers[0].mData;
    size_t capSamples = ioData->mBuffers[0].mDataByteSize / sizeof(int16_t);
    size_t needed = (size_t)inNumberFrames * (size_t)p->channels;
    if (needed > capSamples) needed = capSamples;
    os_unfair_lock_lock(&p->lock);
    if (p->muted) {
        w2w_ring_pop(&p->ring, NULL, needed); memset(dst, 0, needed * sizeof(int16_t));
    } else {
        size_t got = w2w_ring_pop(&p->ring, dst, needed);
        if (got < needed) memset(dst + got, 0, (needed - got) * sizeof(int16_t));
    }
    os_unfair_lock_unlock(&p->lock);
    return noErr;
}

void *w2w_macos_audio_player_create(uint32_t sample_rate, uint32_t channels) {
    if (!w2w_has_default_audio_output()) return NULL;
    uint32_t sr = sample_rate ? sample_rate : 48000, ch = channels ? channels : 2;
    W2wAudioPlayer *p = (W2wAudioPlayer *)calloc(1, sizeof(W2wAudioPlayer));
    if (!p) return NULL;
    p->lock = OS_UNFAIR_LOCK_INIT; p->channels = ch;
    if (!w2w_ring_init(&p->ring, (size_t)sr * ch / 10)) { free(p); return NULL; }
    AudioComponentDescription desc = { kAudioUnitType_Output, kAudioUnitSubType_DefaultOutput, kAudioUnitManufacturer_Apple, 0, 0 };
    AudioComponent comp = AudioComponentFindNext(NULL, &desc);
    if (!comp || AudioComponentInstanceNew(comp, &p->unit) != noErr || !p->unit) { w2w_ring_free(&p->ring); free(p); return NULL; }
    AudioStreamBasicDescription asbd = {
        (Float64)sr, kAudioFormatLinearPCM, kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        ch * (UInt32)sizeof(int16_t), 1, ch * (UInt32)sizeof(int16_t), ch, 16, 0
    };
    UInt32 bufFrames = 240; // 5ms low-latency buffer at 48 kHz
    AudioUnitSetProperty(p->unit, kAudioDevicePropertyBufferFrameSize, kAudioUnitScope_Global, 0, &bufFrames, sizeof(bufFrames));
    AURenderCallbackStruct cb = { w2w_audio_render_cb, p };
    if (AudioUnitSetProperty(p->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &asbd, sizeof(asbd)) != noErr ||
        AudioUnitSetProperty(p->unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &cb, sizeof(cb)) != noErr ||
        AudioUnitInitialize(p->unit) != noErr || AudioOutputUnitStart(p->unit) != noErr) {
        AudioComponentInstanceDispose(p->unit); w2w_ring_free(&p->ring); free(p); return NULL;
    }
    return p;
}

int32_t w2w_macos_audio_player_write(void *handle, const int16_t *pcm, size_t sample_count) {
    if (!handle || !pcm) return -1;
    if (sample_count == 0) return 0;
    W2wAudioPlayer *p = (W2wAudioPlayer *)handle;
    os_unfair_lock_lock(&p->lock); w2w_ring_push(&p->ring, pcm, sample_count); os_unfair_lock_unlock(&p->lock);
    return 0;
}
void w2w_macos_audio_player_set_muted(void *handle, int32_t muted) { if (handle) ((W2wAudioPlayer *)handle)->muted = muted ? 1 : 0; }
void w2w_macos_audio_player_destroy(void *handle) {
    if (!handle) return;
    W2wAudioPlayer *p = (W2wAudioPlayer *)handle;
    AudioOutputUnitStop(p->unit); AudioUnitUninitialize(p->unit); AudioComponentInstanceDispose(p->unit);
    w2w_ring_free(&p->ring); free(p);
}
