// What VideoToolbox offers on this machine: the encoder list, and for H.264 and HEVC whether a
// session can be made with a hardware encoder required, and whether it encodes 60 pictures.
#include <VideoToolbox/VideoToolbox.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <sys/sysctl.h>
static int got, bad; static size_t bytes;
static void out(void *r, void *f, OSStatus s, VTEncodeInfoFlags fl, CMSampleBufferRef b) {
  if (s || (fl & kVTEncodeInfo_FrameDropped) || !b) { bad++; return; }
  got++; bytes += CMBlockBufferGetDataLength(CMSampleBufferGetDataBuffer(b));
}
static void str(CFTypeRef v, char *b, size_t n) { b[0] = 0; if (v && CFGetTypeID(v) == CFStringGetTypeID()) CFStringGetCString(v, b, n, kCFStringEncodingUTF8); }
static double now(void) { mach_timebase_info_data_t t; mach_timebase_info(&t); return mach_absolute_time() * (double)t.numer / t.denom / 1e9; }
static void try(CMVideoCodecType c, const char *n, int w, int h, CFStringRef key) {
  const void *k[] = { key }, *v[] = { kCFBooleanTrue };
  CFDictionaryRef spec = key ? CFDictionaryCreate(0, k, v, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) : NULL;
  VTCompressionSessionRef s = NULL;
  OSStatus r = VTCompressionSessionCreate(0, w, h, c, spec, NULL, NULL, out, NULL, &s);
  printf("%s %dx%d %s: create %d", n, w, h, key ? "hardware required" : "no requirement", (int)r);
  if (r || !s) { printf("\n"); return; }
  VTSessionSetProperty(s, kVTCompressionPropertyKey_RealTime, kCFBooleanFalse);
  VTSessionSetProperty(s, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
  OSStatus p = VTCompressionSessionPrepareToEncodeFrames(s);
  CFTypeRef hw = NULL, id = NULL; char ids[256];
  OSStatus q = VTSessionCopyProperty(s, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, 0, &hw);
  VTSessionCopyProperty(s, kVTCompressionPropertyKey_EncoderID, 0, &id); str(id, ids, sizeof ids);
  printf(", prepare %d, UsingHardware %s (%d), encoder %s", (int)p, hw == kCFBooleanTrue ? "true" : hw ? "false" : "none", (int)q, ids);
  got = bad = 0; bytes = 0; double t = now(); OSStatus e = 0;
  for (int i = 0; i < 60 && !e; i++) {
    CVPixelBufferRef b = NULL;
    if (CVPixelBufferCreate(0, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, NULL, &b)) { printf(", no buffer"); break; }
    CVPixelBufferLockBaseAddress(b, 0);
    for (int pl = 0; pl < 2; pl++) {
      unsigned char *d = CVPixelBufferGetBaseAddressOfPlane(b, pl); size_t st = CVPixelBufferGetBytesPerRowOfPlane(b, pl), hh = CVPixelBufferGetHeightOfPlane(b, pl);
      for (size_t y = 0; y < hh; y++) for (size_t x = 0; x < st; x++) d[y * st + x] = 40 + ((x + y * 3 + i * 5) & 127);
    }
    CVPixelBufferUnlockBaseAddress(b, 0);
    e = VTCompressionSessionEncodeFrame(s, b, CMTimeMake(i, 30), CMTimeMake(1, 30), NULL, NULL, NULL);
    CVPixelBufferRelease(b);
  }
  OSStatus d = VTCompressionSessionCompleteFrames(s, kCMTimeInvalid); t = now() - t;
  printf(", encode %d, complete %d, frames %d, failed %d, %zu bytes, %.2f ms/frame incl. filling\n", (int)e, (int)d, got, bad, bytes, t * 1000 / 60);
  VTCompressionSessionInvalidate(s); CFRelease(s);
}
int main(void) {
  char m[128]; size_t n = sizeof m; int vm = -1; size_t vn = sizeof vm;
  if (!sysctlbyname("machdep.cpu.brand_string", m, &n, 0, 0)) printf("cpu %s\n", m);
  if (!sysctlbyname("kern.hv_vmm_present", &vm, &vn, 0, 0)) printf("running in a VM: %d\n", vm);
  CFArrayRef l = NULL; printf("VTCopyVideoEncoderList %d\n", (int)VTCopyVideoEncoderList(NULL, &l));
  for (CFIndex i = 0; l && i < CFArrayGetCount(l); i++) {
    CFDictionaryRef d = CFArrayGetValueAtIndex(l, i); char a[256], b[256];
    str(CFDictionaryGetValue(d, kVTVideoEncoderList_DisplayName), a, sizeof a); str(CFDictionaryGetValue(d, kVTVideoEncoderList_EncoderID), b, sizeof b);
    printf("  %-40s %-60s hardware %d\n", a, b, CFDictionaryGetValue(d, kVTVideoEncoderList_IsHardwareAccelerated) == kCFBooleanTrue);
  }
  CFStringRef req = kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder;
  for (int i = 0; i < 2; i++) for (int j = 0; j < 2; j++) {
    CMVideoCodecType c = i ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264; const char *n = i ? "HEVC" : "H.264";
    try(c, n, 1920, 1080, j ? NULL : req); if (!j) try(c, n, 3840, 2160, req);
  }
}
