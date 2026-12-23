#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <os/lock.h>
#import <math.h>
#import <stdatomic.h>
#import <stdbool.h>
#import <stdint.h>
#import <string.h>

// Stream state codes shared with src/screen.rs.
static const int32_t STATE_STREAMING = 0;
static const int32_t STATE_LOCKED = 1;
static const int32_t STATE_PERMISSION_REQUIRED = 2;
static const int32_t STATE_STOPPED = 3;
static const int32_t STATE_ERROR = 4;

typedef void (*DuoDeckFrameCallback)(
    void *ctx,
    const uint8_t *data,
    size_t len,
    bool is_keyframe,
    uint16_t width,
    uint16_t height,
    uint64_t pts_us
);

typedef void (*DuoDeckStateCallback)(
    void *ctx,
    int32_t state,
    const char *message
);

typedef void (*DuoDeckCursorCallback)(
    void *ctx,
    double x,
    double y,
    bool visible
);

bool duodeck_screen_is_supported(void) {
    if (@available(macOS 12.3, *)) {
        return NSClassFromString(@"SCStream") != nil;
    }
    return false;
}

bool duodeck_screen_permission_check(void) {
    return CGPreflightScreenCaptureAccess();
}

bool duodeck_screen_permission_request(void) {
    return CGRequestScreenCaptureAccess();
}

bool duodeck_screen_is_locked(void) {
    CFDictionaryRef dict = CGSessionCopyCurrentDictionary();
    if (!dict) {
        return true;
    }
    NSDictionary *ns = CFBridgingRelease(dict);
    NSNumber *locked = ns[@"CGSSessionScreenIsLocked"];
    if (locked && [locked boolValue]) {
        return true;
    }
    NSNumber *onConsole = ns[(__bridge NSString *)kCGSessionOnConsoleKey];
    if (onConsole && ![onConsole boolValue]) {
        return true;
    }
    return false;
}

static void write_err(char *buf, size_t len, NSString *msg) {
    if (!buf || len == 0) return;
    const char *utf8 = msg ? [msg UTF8String] : "unknown error";
    if (!utf8) utf8 = "unknown error";
    strncpy(buf, utf8, len - 1);
    buf[len - 1] = '\0';
}

/// Converts a VideoToolbox H.264 CMSampleBuffer (AVCC 4-byte length-prefixed NALUs)
/// into an Annex-B byte stream (0x00000001 start codes). Handles both contiguous and
/// non-contiguous CMBlockBuffers safely.
static NSData *extract_annex_b(CMSampleBufferRef sampleBuffer, bool *out_keyframe) {
    static const uint8_t startCode[4] = {0x00, 0x00, 0x00, 0x01};

    bool isKeyframe = true;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        if (dict) {
            CFBooleanRef notSync = (CFBooleanRef)CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync);
            if (notSync && CFBooleanGetValue(notSync)) {
                isKeyframe = false;
            }
        }
    }
    if (out_keyframe) *out_keyframe = isKeyframe;

    NSMutableData *out = [NSMutableData dataWithCapacity:65536];

    if (isKeyframe) {
        CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sampleBuffer);
        if (format) {
            size_t paramCount = 0;
            int nalHeaderLen = 0;
            OSStatus st = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format, 0, NULL, NULL, &paramCount, &nalHeaderLen
            );
            if (st == noErr) {
                for (size_t i = 0; i < paramCount; i++) {
                    const uint8_t *param = NULL;
                    size_t paramSize = 0;
                    if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                            format, i, &param, &paramSize, NULL, NULL) == noErr && param && paramSize > 0) {
                        [out appendBytes:startCode length:4];
                        [out appendBytes:param length:paramSize];
                    }
                }
            }
        }
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
    if (!block) return nil;

    size_t lengthAtOffset = 0;
    size_t totalLength = 0;
    char *dataPtr = NULL;
    if (CMBlockBufferGetDataPointer(block, 0, &lengthAtOffset, &totalLength, &dataPtr) != kCMBlockBufferNoErr || !dataPtr) {
        return nil;
    }

    // If the CMBlockBuffer is non-contiguous, copy into a contiguous scratch buffer first.
    NSMutableData *scratch = nil;
    const uint8_t *src = (const uint8_t *)dataPtr;
    if (lengthAtOffset < totalLength) {
        scratch = [NSMutableData dataWithLength:totalLength];
        if (CMBlockBufferCopyDataBytes(block, 0, totalLength, scratch.mutableBytes) != kCMBlockBufferNoErr) {
            return nil;
        }
        src = (const uint8_t *)scratch.bytes;
    }

    size_t offset = 0;
    while (offset + 4 <= totalLength) {
        uint32_t naluLen = 0;
        memcpy(&naluLen, src + offset, 4);
        naluLen = CFSwapInt32BigToHost(naluLen);
        offset += 4;
        if (naluLen == 0 || offset + naluLen > totalLength) {
            break;
        }
        [out appendBytes:startCode length:4];
        [out appendBytes:(src + offset) length:naluLen];
        offset += naluLen;
    }

    return out.length > 0 ? out : nil;
}

static VTCompressionSessionRef create_h264_encoder(
    int32_t width,
    int32_t height,
    int32_t fps,
    int32_t bitrate_kbps,
    VTCompressionOutputCallback callback,
    void *refcon,
    OSStatus *out_status
) {
    VTCompressionSessionRef session = NULL;
    OSStatus status = VTCompressionSessionCreate(
        kCFAllocatorDefault,
        width,
        height,
        kCMVideoCodecType_H264,
        NULL,
        NULL,
        kCFAllocatorDefault,
        callback,
        refcon,
        &session
    );
    if (status != noErr || !session) {
        if (out_status) *out_status = status;
        return NULL;
    }

    VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Main_AutoLevel);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);

    CFNumberRef fpsNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps);
    if (fpsNum) {
        VTSessionSetProperty(session, kVTCompressionPropertyKey_ExpectedFrameRate, fpsNum);
        CFRelease(fpsNum);
    }

    int32_t keyInterval = fps * 2;
    CFNumberRef keyIntervalNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &keyInterval);
    if (keyIntervalNum) {
        VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, keyIntervalNum);
        CFRelease(keyIntervalNum);
    }

    double keyDuration = 2.0;
    CFNumberRef keyDurationNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &keyDuration);
    if (keyDurationNum) {
        VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, keyDurationNum);
        CFRelease(keyDurationNum);
    }

    int32_t bitrate = bitrate_kbps * 1000;
    CFNumberRef bitrateNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &bitrate);
    if (bitrateNum) {
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, bitrateNum);
        CFRelease(bitrateNum);
    }

    // Soft peak cap at 2x average bitrate over 1 second.
    int32_t byteLimit = (bitrate / 8) * 2;
    double oneSecond = 1.0;
    CFNumberRef byteLimitNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &byteLimit);
    CFNumberRef oneSecNum = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &oneSecond);
    if (byteLimitNum && oneSecNum) {
        const void *values[2] = {byteLimitNum, oneSecNum};
        CFArrayRef limits = CFArrayCreate(kCFAllocatorDefault, values, 2, &kCFTypeArrayCallBacks);
        if (limits) {
            VTSessionSetProperty(session, kVTCompressionPropertyKey_DataRateLimits, limits);
            CFRelease(limits);
        }
    }
    if (byteLimitNum) CFRelease(byteLimitNum);
    if (oneSecNum) CFRelease(oneSecNum);

    status = VTCompressionSessionPrepareToEncodeFrames(session);
    if (status != noErr) {
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
        if (out_status) *out_status = status;
        return NULL;
    }

    if (out_status) *out_status = noErr;
    return session;
}

API_AVAILABLE(macos(12.3))
@interface DuoDeckScreenCapture : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    // All mutable capture/encoder ivars below are touched ONLY on `_queue` once started.
    SCStream *_stream;
    VTCompressionSessionRef _encoder;
    dispatch_queue_t _queue;
    dispatch_source_t _lockTimer;
    dispatch_source_t _cursorTimer;
    CGDirectDisplayID _displayID;
    CVPixelBufferRef _lastPixelBuffer;
    CMTime _lastPts;

    // Rust callback gate: every call into `_onFrame` / `_onState` / `_onCursor` holds `_cbLock` and checks `_cbLive`.
    // `stopCapture` sets `_cbLive = false` under `_cbLock` first, so no callback can run or start
    // after `stopCapture` returns and Rust frees `_ctx`.
    os_unfair_lock _cbLock;
    bool _cbLive;
    DuoDeckFrameCallback _onFrame;
    DuoDeckStateCallback _onState;
    DuoDeckCursorCallback _onCursor;
    void *_ctx;

    bool _hasLastCursor;
    double _lastCursorX;
    double _lastCursorY;
    bool _lastCursorVisible;
    uint32_t _cursorTicksSinceEmit;

    uint16_t _width;
    uint16_t _height;
    int32_t _fps;
    int32_t _bitrateKbps;
    atomic_bool _forceKeyframe;
    atomic_bool _stopped;
}
@end

API_AVAILABLE(macos(12.3))
static void emit_frame(
    DuoDeckScreenCapture *cap,
    const uint8_t *data,
    size_t len,
    bool isKeyframe,
    uint64_t ptsUs
) {
    os_unfair_lock_lock(&cap->_cbLock);
    if (cap->_cbLive && cap->_onFrame) {
        cap->_onFrame(cap->_ctx, data, len, isKeyframe, cap->_width, cap->_height, ptsUs);
    }
    os_unfair_lock_unlock(&cap->_cbLock);
}

API_AVAILABLE(macos(12.3))
static void emit_state(DuoDeckScreenCapture *cap, int32_t state, const char *message) {
    os_unfair_lock_lock(&cap->_cbLock);
    if (cap->_cbLive && cap->_onState) {
        cap->_onState(cap->_ctx, state, message);
    }
    os_unfair_lock_unlock(&cap->_cbLock);
}

API_AVAILABLE(macos(12.3))
static void emit_cursor(DuoDeckScreenCapture *cap, double x, double y, bool visible) {
    os_unfair_lock_lock(&cap->_cbLock);
    if (cap->_cbLive && cap->_onCursor) {
        cap->_onCursor(cap->_ctx, x, y, visible);
    }
    os_unfair_lock_unlock(&cap->_cbLock);
}

API_AVAILABLE(macos(12.3))
static void poll_cursor_on_queue(DuoDeckScreenCapture *cap) {
    if (atomic_load(&cap->_stopped) || !cap->_onCursor) return;
    CGEventRef ev = CGEventCreate(NULL);
    if (!ev) return;
    CGPoint loc = CGEventGetLocation(ev);
    CFRelease(ev);

    CGRect bounds = CGDisplayBounds(cap->_displayID);
    if (bounds.size.width <= 0.0 || bounds.size.height <= 0.0) return;

    double nx = (loc.x - bounds.origin.x) / bounds.size.width;
    double ny = (loc.y - bounds.origin.y) / bounds.size.height;
    bool visible = (nx >= 0.0 && nx <= 1.0 && ny >= 0.0 && ny <= 1.0);
    if (nx < 0.0) nx = 0.0; else if (nx > 1.0) nx = 1.0;
    if (ny < 0.0) ny = 0.0; else if (ny > 1.0) ny = 1.0;

    // Also resend about twice a second while still, so a phone that missed an event (one sent before the
    // screen.start reply reached it, or dropped) still learns where a resting cursor is.
    cap->_cursorTicksSinceEmit++;
    if (!cap->_hasLastCursor ||
        cap->_cursorTicksSinceEmit >= 30 ||
        visible != cap->_lastCursorVisible ||
        fabs(nx - cap->_lastCursorX) > 1e-4 ||
        fabs(ny - cap->_lastCursorY) > 1e-4) {
        cap->_hasLastCursor = true;
        cap->_lastCursorX = nx;
        cap->_lastCursorY = ny;
        cap->_lastCursorVisible = visible;
        cap->_cursorTicksSinceEmit = 0;
        emit_cursor(cap, nx, ny, visible);
    }
}

API_AVAILABLE(macos(12.3))
static void encoder_output_cb(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) {
        return;
    }
    DuoDeckScreenCapture *self = (__bridge DuoDeckScreenCapture *)outputCallbackRefCon;
    if (!self || atomic_load(&self->_stopped)) {
        return;
    }

    @autoreleasepool {
        bool isKeyframe = false;
        NSData *annexB = extract_annex_b(sampleBuffer, &isKeyframe);
        if (!annexB || annexB.length == 0) {
            return;
        }
        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
        uint64_t ptsUs = 0;
        if (CMTIME_IS_VALID(pts) && pts.timescale > 0) {
            double sec = CMTimeGetSeconds(pts);
            if (sec > 0.0) {
                ptsUs = (uint64_t)(sec * 1000000.0);
            }
        }
        emit_frame(self, (const uint8_t *)annexB.bytes, annexB.length, isKeyframe, ptsUs);
    }
}

/// Computes an even-dimension target size that fits inside maxW x maxH while keeping the display aspect ratio.
static void fit_dimensions(size_t srcW, size_t srcH, uint32_t maxW, uint32_t maxH, uint16_t *outW, uint16_t *outH) {
    if (srcW == 0 || srcH == 0) {
        *outW = (uint16_t)(maxW & ~1u);
        *outH = (uint16_t)(maxH & ~1u);
        return;
    }
    double scaleW = (double)maxW / (double)srcW;
    double scaleH = (double)maxH / (double)srcH;
    double scale = scaleW < scaleH ? scaleW : scaleH;
    if (scale > 1.0) scale = 1.0;
    uint32_t w = ((uint32_t)((double)srcW * scale)) & ~1u;
    uint32_t h = ((uint32_t)((double)srcH * scale)) & ~1u;
    if (w < 320) w = 320;
    if (h < 200) h = 200;
    *outW = (uint16_t)w;
    *outH = (uint16_t)h;
}

@implementation DuoDeckScreenCapture

/// Must be called on `_queue`.
- (void)encodePixelBufferOnQueue:(CVPixelBufferRef)pixelBuffer pts:(CMTime)pts forceKey:(BOOL)forceKey {
    if (atomic_load(&_stopped) || !_encoder || !pixelBuffer) {
        return;
    }
    // Keep PTS strictly monotonic even when requestKeyframe re-encodes the last buffer.
    if (CMTIME_IS_VALID(_lastPts) && (!CMTIME_IS_VALID(pts) || CMTimeCompare(pts, _lastPts) <= 0)) {
        pts = CMTimeAdd(_lastPts, CMTimeMake(1, 1000000));
    }
    _lastPts = pts;
    CMTime duration = CMTimeMake(1, _fps);
    // Always consume `_forceKeyframe` so a forced keyframe never triggers a second consecutive IDR.
    BOOL key = atomic_exchange(&_forceKeyframe, false) || forceKey;
    NSDictionary *frameProps = key
        ? @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES}
        : nil;
    VTCompressionSessionEncodeFrame(
        _encoder,
        pixelBuffer,
        pts,
        duration,
        (__bridge CFDictionaryRef)frameProps,
        NULL,
        NULL
    );
}

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
    ofType:(SCStreamOutputType)type
{
    // Delivered on `_queue` (our sampleHandlerQueue).
    if (type != SCStreamOutputTypeScreen || atomic_load(&_stopped) || !_encoder) {
        return;
    }

    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        if (dict) {
            NSNumber *statusNum = (__bridge NSNumber *)CFDictionaryGetValue(dict, (__bridge const void *)SCStreamFrameInfoStatus);
            if (statusNum && statusNum.integerValue != SCFrameStatusComplete) {
                return;
            }
        }
    }

    CVImageBufferRef pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pixelBuffer) {
        return;
    }

    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    if (_lastPixelBuffer) {
        CVPixelBufferRelease(_lastPixelBuffer);
    }
    _lastPixelBuffer = CVPixelBufferRetain(pixelBuffer);

    [self encodePixelBufferOnQueue:pixelBuffer pts:pts forceKey:NO];
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    // Route onto `_queue` so all ivar reads/mutations are serialized.
    NSString *errText = error ? [error.localizedDescription copy] : @"Stream stopped";
    dispatch_async(_queue, ^{
        if (atomic_exchange(&self->_stopped, true)) {
            return;
        }
        if (self->_lockTimer) {
            dispatch_source_cancel(self->_lockTimer);
            self->_lockTimer = nil;
        }
        if (self->_cursorTimer) {
            dispatch_source_cancel(self->_cursorTimer);
            self->_cursorTimer = nil;
        }
        if (duodeck_screen_is_locked()) {
            emit_state(self, STATE_LOCKED, "Mac screen is locked");
        } else if (!duodeck_screen_permission_check()) {
            emit_state(self, STATE_PERMISSION_REQUIRED, "Screen Recording permission is required");
        } else {
            emit_state(self, STATE_ERROR, errText.UTF8String ?: "Stream stopped");
        }
    });
}

- (void)requestKeyframe {
    atomic_store(&_forceKeyframe, true);
    // Re-encode the last retained Complete frame on `_queue` so a static Mac desktop
    // immediately produces an IDR keyframe without waiting for screen changes.
    dispatch_async(_queue, ^{
        if (atomic_load(&self->_stopped) || !self->_encoder || !self->_lastPixelBuffer) {
            return;
        }
        CMTime nextPts = CMTIME_IS_VALID(self->_lastPts)
            ? CMTimeAdd(self->_lastPts, CMTimeMake(1, 1000000))
            : CMTimeMake(0, self->_fps);
        [self encodePixelBufferOnQueue:self->_lastPixelBuffer pts:nextPts forceKey:YES];
    });
}

- (void)stopCapture {
    // 1. Immediately close the callback gate under `_cbLock` so once this returns no
    //    callback into Rust is in-flight or can start.
    os_unfair_lock_lock(&_cbLock);
    _cbLive = false;
    os_unfair_lock_unlock(&_cbLock);
    atomic_store(&_stopped, true);

    // 2. Grab `_stream` on `_queue` and stop SCStream outside `_queue` (waiting up to 2 s).
    __block SCStream *streamToStop = nil;
    dispatch_sync(_queue, ^{
        if (self->_lockTimer) {
            dispatch_source_cancel(self->_lockTimer);
            self->_lockTimer = nil;
        }
        if (self->_cursorTimer) {
            dispatch_source_cancel(self->_cursorTimer);
            self->_cursorTimer = nil;
        }
        streamToStop = self->_stream;
        self->_stream = nil;
    });

    if (streamToStop) {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [streamToStop stopCaptureWithCompletionHandler:^(NSError * _Nullable error) {
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
    }

    // 3. Flush and invalidate VideoToolbox encoder and release retained pixel buffer on `_queue`.
    dispatch_sync(_queue, ^{
        if (self->_encoder) {
            VTCompressionSessionCompleteFrames(self->_encoder, kCMTimeInvalid);
            VTCompressionSessionInvalidate(self->_encoder);
            CFRelease(self->_encoder);
            self->_encoder = NULL;
        }
        if (self->_lastPixelBuffer) {
            CVPixelBufferRelease(self->_lastPixelBuffer);
            self->_lastPixelBuffer = NULL;
        }
    });
}

@end

void *duodeck_screen_start(
    uint32_t max_width,
    uint32_t max_height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    bool shows_cursor,
    DuoDeckFrameCallback on_frame,
    DuoDeckStateCallback on_state,
    DuoDeckCursorCallback on_cursor,
    void *ctx,
    uint16_t *out_width,
    uint16_t *out_height,
    char *err_buf,
    size_t err_len
) {
    if (@available(macOS 12.3, *)) {
        if (NSClassFromString(@"SCStream") == nil) {
            write_err(err_buf, err_len, @"ScreenCaptureKit is unavailable on this macOS version");
            return NULL;
        }
        @autoreleasepool {
            if (!duodeck_screen_permission_check()) {
                write_err(err_buf, err_len, @"Screen Recording permission is required");
                return NULL;
            }
            if (duodeck_screen_is_locked()) {
                write_err(err_buf, err_len, @"Mac screen is locked");
                return NULL;
            }

            __block SCShareableContent *content = nil;
            __block NSError *contentErr = nil;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:YES
                                                         completionHandler:^(SCShareableContent *c, NSError *err) {
                content = c;
                contentErr = err;
                dispatch_semaphore_signal(sem);
            }];
            if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC))) != 0) {
                write_err(err_buf, err_len, @"Timed out querying displays");
                return NULL;
            }
            if (contentErr || !content || content.displays.count == 0) {
                write_err(err_buf, err_len, contentErr ? contentErr.localizedDescription : @"No display available");
                return NULL;
            }

            CGDirectDisplayID mainID = CGMainDisplayID();
            SCDisplay *display = content.displays.firstObject;
            for (SCDisplay *d in content.displays) {
                if (d.displayID == mainID) {
                    display = d;
                    break;
                }
            }

            uint16_t encW = 0, encH = 0;
            fit_dimensions((size_t)display.width, (size_t)display.height, max_width, max_height, &encW, &encH);

            DuoDeckScreenCapture *cap = [[DuoDeckScreenCapture alloc] init];
            cap->_queue = dispatch_queue_create("com.duodeck.screen.capture", DISPATCH_QUEUE_SERIAL);
            cap->_cbLock = OS_UNFAIR_LOCK_INIT;
            cap->_cbLive = true;
            cap->_onFrame = on_frame;
            cap->_onState = on_state;
            cap->_onCursor = shows_cursor ? NULL : on_cursor;
            cap->_ctx = ctx;
            cap->_displayID = display.displayID;
            cap->_hasLastCursor = false;
            cap->_lastCursorX = 0.0;
            cap->_lastCursorY = 0.0;
            cap->_lastCursorVisible = false;
            cap->_cursorTicksSinceEmit = 0;
            cap->_width = encW;
            cap->_height = encH;
            cap->_fps = (int32_t)fps;
            cap->_bitrateKbps = (int32_t)bitrate_kbps;
            cap->_lastPixelBuffer = NULL;
            cap->_lastPts = kCMTimeInvalid;
            atomic_init(&cap->_forceKeyframe, true);
            atomic_init(&cap->_stopped, false);

            OSStatus encStatus = noErr;
            cap->_encoder = create_h264_encoder(
                (int32_t)encW,
                (int32_t)encH,
                (int32_t)fps,
                (int32_t)bitrate_kbps,
                encoder_output_cb,
                (__bridge void *)cap,
                &encStatus
            );
            if (!cap->_encoder) {
                write_err(err_buf, err_len, [NSString stringWithFormat:@"VideoToolbox encoder failed (%d)", (int)encStatus]);
                return NULL;
            }

            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
            SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
            cfg.width = encW;
            cfg.height = encH;
            cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)fps);
            cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
            cfg.showsCursor = shows_cursor ? YES : NO;
            cfg.queueDepth = 3;
            cfg.scalesToFit = YES;

            SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:cap];
            NSError *addErr = nil;
            if (![stream addStreamOutput:cap type:SCStreamOutputTypeScreen sampleHandlerQueue:cap->_queue error:&addErr]) {
                [cap stopCapture];
                write_err(err_buf, err_len, addErr ? addErr.localizedDescription : @"Failed to attach stream output");
                return NULL;
            }

            // Install `_stream` and `_lockTimer` on `_queue` BEFORE starting capture so
            // `didStopWithError:` can never race with ivar initialization (B1/N8).
            dispatch_sync(cap->_queue, ^{
                cap->_stream = stream;
                dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, cap->_queue);
                dispatch_source_set_timer(timer, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), NSEC_PER_SEC, NSEC_PER_SEC / 4);
                __weak DuoDeckScreenCapture *weakCap = cap;
                dispatch_source_set_event_handler(timer, ^{
                    DuoDeckScreenCapture *strongCap = weakCap;
                    if (!strongCap || atomic_load(&strongCap->_stopped)) return;
                    if (duodeck_screen_is_locked()) {
                        if (!atomic_exchange(&strongCap->_stopped, true)) {
                            if (strongCap->_lockTimer) {
                                dispatch_source_cancel(strongCap->_lockTimer);
                                strongCap->_lockTimer = nil;
                            }
                            if (strongCap->_cursorTimer) {
                                dispatch_source_cancel(strongCap->_cursorTimer);
                                strongCap->_cursorTimer = nil;
                            }
                            emit_state(strongCap, STATE_LOCKED, "Mac screen is locked");
                            SCStream *s = strongCap->_stream;
                            strongCap->_stream = nil;
                            if (s) {
                                [s stopCaptureWithCompletionHandler:^(NSError * _Nullable err) {}];
                            }
                        }
                    }
                });
                cap->_lockTimer = timer;
                dispatch_resume(timer);

                if (!shows_cursor && on_cursor) {
                    dispatch_source_t ctimer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, cap->_queue);
                    // ~60 Hz; start 16 ms after capture begins so screen.start reply reaches the client first.
                    uint64_t interval = 16666667ULL;
                    dispatch_source_set_timer(ctimer, dispatch_time(DISPATCH_TIME_NOW, (int64_t)interval), interval, 4 * NSEC_PER_MSEC);
                    dispatch_source_set_event_handler(ctimer, ^{
                        DuoDeckScreenCapture *strongCap = weakCap;
                        if (!strongCap) return;
                        poll_cursor_on_queue(strongCap);
                    });
                    cap->_cursorTimer = ctimer;
                    dispatch_resume(ctimer);
                }
            });

            __block NSError *startErr = nil;
            dispatch_semaphore_t startSem = dispatch_semaphore_create(0);
            [stream startCaptureWithCompletionHandler:^(NSError * _Nullable err) {
                startErr = err;
                dispatch_semaphore_signal(startSem);
            }];
            if (dispatch_semaphore_wait(startSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC))) != 0) {
                [cap stopCapture];
                write_err(err_buf, err_len, @"Timed out starting screen capture");
                return NULL;
            }
            if (startErr) {
                [cap stopCapture];
                write_err(err_buf, err_len, startErr.localizedDescription);
                return NULL;
            }

            if (out_width) *out_width = encW;
            if (out_height) *out_height = encH;
            return (void *)CFBridgingRetain(cap);
        }
    } else {
        write_err(err_buf, err_len, @"ScreenCaptureKit requires macOS 12.3 or later");
        return NULL;
    }
}

void duodeck_screen_request_keyframe(void *handle) {
    if (!handle) return;
    if (@available(macOS 12.3, *)) {
        DuoDeckScreenCapture *cap = (__bridge DuoDeckScreenCapture *)handle;
        [cap requestKeyframe];
    }
}

void duodeck_screen_stop(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            DuoDeckScreenCapture *cap = (DuoDeckScreenCapture *)CFBridgingRelease(handle);
            [cap stopCapture];
        }
    }
}

// --- Encoder self-test (no Screen Recording permission required) ---

typedef struct {
    bool got_frame;
    bool got_keyframe;
    bool valid_annex_b;
    size_t bytes;
} EncoderTestState;

static void test_encoder_cb(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) return;
    EncoderTestState *st = (EncoderTestState *)outputCallbackRefCon;
    @autoreleasepool {
        bool kf = false;
        NSData *annexB = extract_annex_b(sampleBuffer, &kf);
        if (annexB && annexB.length >= 8) {
            const uint8_t *p = (const uint8_t *)annexB.bytes;
            st->got_frame = true;
            st->got_keyframe = kf;
            st->valid_annex_b = (p[0] == 0x00 && p[1] == 0x00 && p[2] == 0x00 && p[3] == 0x01);
            st->bytes = annexB.length;
        }
    }
}

int32_t duodeck_screen_test_encoder(uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate_kbps) {
    @autoreleasepool {
        EncoderTestState state = {false, false, false, 0};
        OSStatus status = noErr;
        VTCompressionSessionRef session = create_h264_encoder(
            (int32_t)width, (int32_t)height, (int32_t)fps, (int32_t)bitrate_kbps,
            test_encoder_cb, &state, &status
        );
        if (!session) return -1;

        CVPixelBufferRef pixelBuffer = NULL;
        CVReturn cv = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            NULL,
            &pixelBuffer
        );
        if (cv != kCVReturnSuccess || !pixelBuffer) {
            VTCompressionSessionInvalidate(session);
            CFRelease(session);
            return -2;
        }

        CVPixelBufferLockBaseAddress(pixelBuffer, 0);
        size_t planes = CVPixelBufferGetPlaneCount(pixelBuffer);
        for (size_t i = 0; i < planes; i++) {
            void *base = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, i);
            size_t bpr = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, i);
            size_t h = CVPixelBufferGetHeightOfPlane(pixelBuffer, i);
            if (base) memset(base, i == 0 ? 0x40 : 0x80, bpr * h);
        }
        CVPixelBufferUnlockBaseAddress(pixelBuffer, 0);

        NSDictionary *props = @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES};
        status = VTCompressionSessionEncodeFrame(
            session,
            pixelBuffer,
            CMTimeMake(0, (int32_t)fps),
            CMTimeMake(1, (int32_t)fps),
            (__bridge CFDictionaryRef)props,
            NULL,
            NULL
        );
        CVPixelBufferRelease(pixelBuffer);
        if (status != noErr) {
            VTCompressionSessionInvalidate(session);
            CFRelease(session);
            return -3;
        }

        status = VTCompressionSessionCompleteFrames(session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(session);
        CFRelease(session);
        if (status != noErr) return -4;

        if (!state.got_frame || !state.got_keyframe || !state.valid_annex_b || state.bytes < 16) {
            return -5;
        }
        return 0;
    }
}

// ---- webcam photo, webcam video and microphone recording (builtins/media/capture.rs) -----------------------------
// Each call blocks, so Rust runs them on a blocking thread. Results: 0 done, -1 no permission or already running,
// -2 failed, -3 no camera.

#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <CoreImage/CoreImage.h>

static BOOL duodeck_access(AVMediaType type) {
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:type];
    if (status == AVAuthorizationStatusAuthorized) return YES;
    if (status != AVAuthorizationStatusNotDetermined) return NO;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL granted = NO;
    [AVCaptureDevice requestAccessForMediaType:type completionHandler:^(BOOL ok) {
        granted = ok;
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC));
    return granted;
}

static AVAudioRecorder *gAudio;

int duodeck_audio_start(const char *path) {
    if (gAudio || !duodeck_access(AVMediaTypeAudio)) return -1;
    NSDictionary *settings = @{ AVFormatIDKey: @(kAudioFormatMPEG4AAC), AVSampleRateKey: @44100.0, AVNumberOfChannelsKey: @1 };
    NSError *error = nil;
    gAudio = [[AVAudioRecorder alloc] initWithURL:[NSURL fileURLWithPath:@(path)] settings:settings error:&error];
    if (!gAudio || ![gAudio record]) {
        gAudio = nil;
        return -2;
    }
    return 0;
}

void duodeck_audio_stop(void) {
    [gAudio stop];
    gAudio = nil;
}

@interface DuoDeckMovie : NSObject <AVCaptureFileOutputRecordingDelegate>
@property(nonatomic) dispatch_semaphore_t finished;
@end
@implementation DuoDeckMovie
- (void)captureOutput:(AVCaptureFileOutput *)output
    didFinishRecordingToOutputFileAtURL:(NSURL *)url
                        fromConnections:(NSArray<AVCaptureConnection *> *)connections
                                  error:(NSError *)error {
    dispatch_semaphore_signal(self.finished);
}
@end

static AVCaptureSession *gVideoSession;
static AVCaptureMovieFileOutput *gMovie;
static DuoDeckMovie *gMovieDelegate;

int duodeck_video_start(const char *path) {
    if (gVideoSession || !duodeck_access(AVMediaTypeVideo)) return -1;
    AVCaptureDevice *camera = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    if (!camera) return -3;
    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:camera error:&error];
    AVCaptureSession *session = [AVCaptureSession new];
    AVCaptureMovieFileOutput *movie = [AVCaptureMovieFileOutput new];
    if (!input || ![session canAddInput:input] || ![session canAddOutput:movie]) return -2;
    [session addInput:input];
    [session addOutput:movie];
    [session startRunning];
    gMovieDelegate = [DuoDeckMovie new];
    gMovieDelegate.finished = dispatch_semaphore_create(0);
    [movie startRecordingToOutputFileURL:[NSURL fileURLWithPath:@(path)] recordingDelegate:gMovieDelegate];
    gVideoSession = session;
    gMovie = movie;
    return 0;
}

void duodeck_video_stop(void) {
    if (!gVideoSession) return;
    [gMovie stopRecording];
    dispatch_semaphore_wait(gMovieDelegate.finished, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC));
    [gVideoSession stopRunning];
    gVideoSession = nil;
    gMovie = nil;
    gMovieDelegate = nil;
}

@interface DuoDeckFrame : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate>
@property(nonatomic) int seen;
@property(nonatomic) BOOL saved;
@property(nonatomic, copy) NSString *path;
@property(nonatomic) dispatch_semaphore_t done;
@end
@implementation DuoDeckFrame
- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sample
           fromConnection:(AVCaptureConnection *)connection {
    // The first frames are dark while the camera settles its exposure.
    if (++self.seen < 10 || self.saved) return;
    CVImageBufferRef pixels = CMSampleBufferGetImageBuffer(sample);
    if (!pixels) return;
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCIImage:[CIImage imageWithCVImageBuffer:pixels]];
    NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    self.saved = [png writeToFile:self.path atomically:YES];
    dispatch_semaphore_signal(self.done);
}
@end

int duodeck_photo(const char *path) {
    if (gVideoSession || !duodeck_access(AVMediaTypeVideo)) return -1;
    AVCaptureDevice *camera = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    if (!camera) return -3;
    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:camera error:&error];
    AVCaptureSession *session = [AVCaptureSession new];
    AVCaptureVideoDataOutput *frames = [AVCaptureVideoDataOutput new];
    if (!input || ![session canAddInput:input] || ![session canAddOutput:frames]) return -2;
    DuoDeckFrame *frame = [DuoDeckFrame new];
    frame.path = @(path);
    frame.done = dispatch_semaphore_create(0);
    [frames setSampleBufferDelegate:frame queue:dispatch_queue_create("duodeck.photo", DISPATCH_QUEUE_SERIAL)];
    [session addInput:input];
    [session addOutput:frames];
    [session startRunning];
    dispatch_semaphore_wait(frame.done, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC));
    [session stopRunning];
    return frame.saved ? 0 : -2;
}
