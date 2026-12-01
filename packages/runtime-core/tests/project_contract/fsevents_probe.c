// Load only into the macOS contract-test process with DYLD_INSERT_LIBRARIES.
// The start and schedule hooks report actual CoreServices calls even when no callback arrives.
#include <CoreServices/CoreServices.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void probe_schedule(FSEventStreamRef stream, CFRunLoopRef loop, CFStringRef mode) {
    FSEventStreamScheduleWithRunLoop(stream, loop, mode);
    fprintf(stderr, "fsevents-probe pid=%d stream=%p scheduled loop=%p current=%d default_mode=%d\n",
            getpid(), (void *)stream, (const void *)loop, loop == CFRunLoopGetCurrent(),
            CFEqual(mode, kCFRunLoopDefaultMode));
}

static Boolean probe_start(FSEventStreamRef stream) {
    Boolean started = FSEventStreamStart(stream);
    fprintf(stderr, "fsevents-probe pid=%d stream=%p FSEventStreamStart=%d\n",
            getpid(), (void *)stream, (int)started);
    return started;
}

static void discard_events(ConstFSEventStreamRef stream, void *info, size_t count,
                           void *paths, const FSEventStreamEventFlags flags[],
                           const FSEventStreamEventId ids[]) {
    (void)stream; (void)info; (void)count; (void)paths; (void)flags; (void)ids;
}

static FSEventStreamRef probe_create(CFAllocatorRef allocator, FSEventStreamCallback callback,
                                     FSEventStreamContext *context, CFArrayRef paths,
                                     FSEventStreamEventId since, CFTimeInterval latency,
                                     FSEventStreamCreateFlags flags) {
    const char *silent = getenv("HACK_TEST_SILENT_FSEVENTS");
    if (silent && strcmp(silent, "1") == 0) {
        callback = discard_events;
        fprintf(stderr, "fsevents-probe pid=%d callback=suppressed\n", getpid());
    }
    return FSEventStreamCreate(allocator, callback, context, paths, since, latency, flags);
}

// dyld reads pairs of replacement and original addresses from this Mach-O section.
__attribute__((used, section("__DATA,__interpose")))
static const struct { const void *replacement, *original; } hooks[] = {
    {probe_schedule, FSEventStreamScheduleWithRunLoop},
    {probe_start, FSEventStreamStart},
    {probe_create, FSEventStreamCreate},
};
