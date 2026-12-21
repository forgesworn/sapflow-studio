// Input only. The CoreMIDI callback never touches Rust, the camera or a file.
// Each arm has a new mailbox, retained by the receive block until it returns.
#import <CoreMIDI/CoreMIDI.h>
#import <Foundation/Foundation.h>
#include <stdatomic.h>
#include <time.h>

typedef struct {
    uint32_t endpoint;
    int32_t uid;
    uint64_t generation;
    char name[256];
} SFMidiSource;
_Static_assert(sizeof(SFMidiSource) == 272, "Rust MIDI source size");

@interface SFMidiInput : NSObject {
  @public
    MIDIPortRef port;
    SFMidiSource source;
    _Atomic(uint32_t) held;
    _Atomic(uint64_t) presses[4];
}
@end
@implementation SFMidiInput
@end

// CoreMIDI discourages disposing the last client. Lazily initialise a shared
// client on explicit scan. It has no ports or subscriptions while disarmed.
static _Atomic(uint64_t) generation;
static MIDIClientRef client(void) {
    static MIDIClientRef shared;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        MIDIClientCreateWithBlock(CFSTR("Sapflow Studio"), &shared, ^(const MIDINotification *n) {
            // Fail closed on a removal or driver error. Never silently follow
            // a reconnected or reassigned source, even with the same name.
            if (n->messageID == kMIDIMsgObjectRemoved || n->messageID == kMIDIMsgIOError) {
                atomic_fetch_add(&generation, 1);
            } else if (n->messageID == kMIDIMsgPropertyChanged) {
                const MIDIObjectPropertyChangeNotification *change = (const void *)n;
                CFStringRef key = change->propertyName;
                if (key && (CFEqual(key, kMIDIPropertyOffline) || CFEqual(key, kMIDIPropertyUniqueID) ||
                            CFEqual(key, kMIDIPropertyDriverOwner)))
                    atomic_fetch_add(&generation, 1);
            }
        });
    });
    return shared;
}

static NSString *property(MIDIObjectRef object, CFStringRef key) {
    CFStringRef value = NULL;
    if (MIDIObjectGetStringProperty(object, key, &value))
        return nil;
    return CFBridgingRelease(value);
}

static int32_t usbSource(MIDIEndpointRef endpoint) {
    MIDIEntityRef entity = 0;
    MIDIDeviceRef device = 0;
    SInt32 offline = 0, uid = 0;
    if (!endpoint || MIDIEndpointGetEntity(endpoint, &entity) || !entity ||
        MIDIEntityGetDevice(entity, &device) || !device ||
        MIDIObjectGetIntegerProperty(endpoint, kMIDIPropertyUniqueID, &uid))
        return 0;
    OSStatus status = MIDIObjectGetIntegerProperty(device, kMIDIPropertyOffline, &offline);
    if ((status && status != kMIDIUnknownProperty) || offline)
        return 0;
    // A physical USB input on Apple's class driver only. No RTP MIDI,
    // Bluetooth, IAC buses, app-created virtual endpoints or name matching.
    NSString *owner = property(device, kMIDIPropertyDriverOwner);
    if (![owner isEqualToString:@"com.apple.AppleMIDIUSBDriver"] &&
        ![owner isEqualToString:@"AppleMIDIUSBDriver"] &&
        ![owner isEqualToString:@"com.apple.AppleUSBMIDIDriver"])
        return 0;
    return uid;
}

int32_t sf_midi_list(SFMidiSource *out, uint32_t capacity) {
    @autoreleasepool {
        if (@available(macOS 11.0, *)) {
            if (!client())
                return -1;
            uint64_t before = atomic_load(&generation);
            ItemCount count = MIN(MIDIGetNumberOfSources(), 256);
            uint32_t n = 0;
            for (ItemCount i = 0; i < count && n < capacity; ++i) {
                MIDIEndpointRef endpoint = MIDIGetSource(i);
                int32_t uid = usbSource(endpoint);
                if (!uid)
                    continue;
                SFMidiSource item = {.endpoint = endpoint, .uid = uid, .generation = before};
                NSString *name = property(endpoint, kMIDIPropertyDisplayName);
                if (![name getCString:item.name maxLength:sizeof(item.name) encoding:NSUTF8StringEncoding])
                    continue;
                out[n++] = item;
            }
            return before == atomic_load(&generation) ? (int32_t)n : -1;
        }
        return -1;
    }
}

// MIDI 1.0 UMP, group zero, channel 1. Accept only press edges. Notes and
// CCs keep separate down states even when they map to the same button.
uint32_t sf_midi_edges(const uint32_t *words, uint32_t count, _Atomic(uint32_t) *held) {
    uint32_t edges = 0;
    for (uint32_t i = 0; i < count; ++i) {
        uint32_t word = words[i];
        if ((word >> 28) > 2)
            break; // Never mistake a SysEx or multi-word payload for a button.
        uint32_t status = word >> 16;
        uint32_t key = (word >> 8) & 255, value = word & 255;
        if (value > 127)
            continue;
        uint32_t index;
        bool pressed;
        if ((status == 0x2090 || status == 0x2080) && key >= 60 && key <= 63) {
            index = key - 60;
            pressed = status == 0x2090 && value != 0;
        } else if (status == 0x20b0 && key >= 20 && key <= 23) {
            index = key - 20 + 4;
            pressed = value >= 64;
        } else {
            continue;
        }
        uint32_t bit = 1u << index;
        if (!pressed)
            atomic_fetch_and(held, ~bit);
        else if (!(atomic_fetch_or(held, bit) & bit))
            edges |= 1u << (index % 4);
    }
    return edges;
}

static void receive(SFMidiInput *input, const MIDIEventList *events) {
    if (events->protocol != kMIDIProtocol_1_0 || events->numPackets > 64)
        return;
    const MIDIEventPacket *packet = events->packet;
    uint32_t edges = 0;
    for (uint32_t n = 0; n < events->numPackets; ++n) {
        if (packet->wordCount > 64)
            break;
        edges |= sf_midi_edges(packet->words, packet->wordCount, &input->held);
        packet = MIDIEventPacketNext(packet);
    }
    if (edges) {
        uint64_t now = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
        for (unsigned i = 0; i < 4; ++i)
            if (edges & (1u << i))
                atomic_store(&input->presses[i], now);
    }
}

void *sf_midi_arm(const SFMidiSource *chosen) {
    @autoreleasepool {
        if (@available(macOS 11.0, *)) {
            if (!client() || !chosen->uid || usbSource(chosen->endpoint) != chosen->uid ||
                chosen->generation != atomic_load(&generation))
                return NULL;
            SFMidiInput *input = [SFMidiInput new];
            input->source = *chosen;
            if (MIDIInputPortCreateWithProtocol(client(), CFSTR("Take cues"), kMIDIProtocol_1_0,
                                                &input->port, ^(const MIDIEventList *events, void *ref) {
                                                    (void)ref;
                                                    receive(input, events);
                                                }))
                return NULL;
            if (MIDIPortConnectSource(input->port, chosen->endpoint, NULL)) {
                MIDIPortDispose(input->port);
                return NULL;
            }
            return (__bridge_retained void *)input;
        }
        return NULL;
    }
}

int32_t sf_midi_poll(void *handle) {
    SFMidiInput *input = (__bridge SFMidiInput *)handle;
    uint32_t mask = 0;
    for (unsigned i = 0; i < 4; ++i) {
        uint64_t time = atomic_exchange(&input->presses[i], 0);
        // Discard old presses after a UI pause or sleep.
        if (time && clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) - time <= 250000000)
            mask |= 1u << i;
    }
    return input->source.generation == atomic_load(&generation) ? (int32_t)mask : -1;
}

void sf_midi_close(void *handle) {
    @autoreleasepool {
        SFMidiInput *input = (__bridge_transfer SFMidiInput *)handle;
        MIDIPortDisconnectSource(input->port, input->source.endpoint);
        MIDIPortDispose(input->port);
    }
}
