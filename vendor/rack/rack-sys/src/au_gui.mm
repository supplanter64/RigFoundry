#include "rack_au.h"
#import <AudioToolbox/AudioToolbox.h>
#import <AudioToolbox/AUCocoaUIView.h>
#import <CoreAudioKit/CoreAudioKit.h>
#import <AppKit/AppKit.h>
#import <CoreFoundation/CoreFoundation.h>
#include <cstdlib>
#include <cstring>
#include <dispatch/dispatch.h>

@interface RackAUWindowDelegate : NSObject <NSWindowDelegate>
@property (weak) NSWindow* hostWindow;
@property (weak) NSView* pluginView;
@property (assign) BOOL syncingSize;
- (void)pluginViewFrameDidChange:(NSNotification*)note;
@end

@implementation RackAUWindowDelegate
- (BOOL)windowShouldClose:(NSWindow*)sender {
    // Hide instead of destroying so clicking "Open Plugin UI" reopens cleanly without UAF
    [sender orderOut:nil];
    return NO;
}

- (void)pluginViewFrameDidChange:(NSNotification*)note {
    NSView* v = self.pluginView;
    NSWindow* win = self.hostWindow;
    if (!v || !win || self.syncingSize) return;
    NSSize sz = v.frame.size;
    if (sz.width < 120 || sz.height < 80 || sz.width > 4000 || sz.height > 3000) return;
    NSSize cur = win.contentView ? win.contentView.frame.size : NSZeroSize;
    if (fabs(cur.width - sz.width) > 2.0 || fabs(cur.height - sz.height) > 2.0) {
        self.syncingSize = YES;
        [win setContentSize:sz];
        self.syncingSize = NO;
    }
}
@end

// Helper class for fallback generic UI slider callbacks
@interface RackAUSliderTarget : NSObject
@property (assign) AudioComponentInstance audioUnit;
@property (assign) AudioUnitParameterID parameterID;
@property (weak) NSTextField* valueLabel;
- (void)sliderChanged:(NSSlider*)slider;
@end

@implementation RackAUSliderTarget
- (void)sliderChanged:(NSSlider*)slider {
    AudioUnitParameterValue value = (AudioUnitParameterValue)[slider doubleValue];
    AudioUnitSetParameter(self.audioUnit, self.parameterID, kAudioUnitScope_Global, 0, value, 0);
    if (self.valueLabel) {
        [self.valueLabel setStringValue:[NSString stringWithFormat:@"%.2f", value]];
    }
}
@end

// GUI implementation structure (compiled with -fobjc-arc)
struct RackAUGui {
    AudioComponentInstance audio_unit = NULL;
    NSViewController* view_controller = nil; // For AUv3
    NSView* view = nil;                      // For AUv2, AUGenericView, or generic UI
    id cocoa_factory = nil;                  // Retain AUCocoaUIBase factory for lifetime of view
    NSWindow* window = nil;
    RackAUWindowDelegate* delegate = nil;
    NSMutableArray* slider_targets = nil;
    bool shown_once = false;
    bool observing_frame = false;
    bool is_generic_fallback = false;
    char error_message[256] = {0};
};

// ============================================================================
// Fallback Generic UI (used only if AUv2 CocoaUI, AUv3 VC, and AUGenericView all fail)
// ============================================================================

static NSView* create_generic_ui(AudioComponentInstance audio_unit, NSMutableArray** out_targets) {
    @autoreleasepool {
        NSMutableArray* targets = [[NSMutableArray alloc] init];
        UInt32 size = 0;
        OSStatus status = AudioUnitGetPropertyInfo(
            audio_unit,
            kAudioUnitProperty_ParameterList,
            kAudioUnitScope_Global,
            0,
            &size,
            NULL
        );

        UInt32 param_count = (status == noErr && size > 0) ? (size / sizeof(AudioUnitParameterID)) : 0;
        if (param_count == 0) {
            NSTextField* label = [[NSTextField alloc] initWithFrame:NSMakeRect(20, 20, 420, 40)];
            [label setStringValue:@"This AudioUnit does not expose a custom UI or parameters."];
            [label setBezeled:NO];
            [label setDrawsBackground:NO];
            [label setEditable:NO];
            [label setSelectable:NO];
            [label setAlignment:NSTextAlignmentCenter];
            if (out_targets) *out_targets = targets;
            return label;
        }

        AudioUnitParameterID* param_ids = (AudioUnitParameterID*)malloc(size);
        if (!param_ids) {
            if (out_targets) *out_targets = targets;
            return [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 480, 320)];
        }

        if (AudioUnitGetProperty(audio_unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, param_ids, &size) != noErr) {
            free(param_ids);
            if (out_targets) *out_targets = targets;
            return [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 480, 320)];
        }

        NSStackView* stackView = [[NSStackView alloc] initWithFrame:NSMakeRect(0, 0, 520, 420)];
        [stackView setOrientation:NSUserInterfaceLayoutOrientationVertical];
        [stackView setAlignment:NSLayoutAttributeLeading];
        [stackView setEdgeInsets:NSEdgeInsetsMake(16, 16, 16, 16)];
        [stackView setSpacing:10];

        UInt32 display_count = param_count > 32 ? 32 : param_count;
        for (UInt32 i = 0; i < display_count; i++) {
            AudioUnitParameterID param_id = param_ids[i];
            AudioUnitParameterInfo info;
            UInt32 infoSize = sizeof(AudioUnitParameterInfo);
            if (AudioUnitGetProperty(audio_unit, kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, param_id, &info, &infoSize) != noErr) {
                continue;
            }
            char name_buffer[256] = {0};
            if (info.cfNameString != NULL) {
                CFStringGetCString(info.cfNameString, name_buffer, sizeof(name_buffer), kCFStringEncodingUTF8);
                if (info.flags & kAudioUnitParameterFlag_CFNameRelease) {
                    CFRelease(info.cfNameString);
                }
            } else {
                snprintf(name_buffer, sizeof(name_buffer), "Parameter %u", (unsigned)param_id);
            }

            NSStackView* rowView = [[NSStackView alloc] init];
            [rowView setOrientation:NSUserInterfaceLayoutOrientationHorizontal];
            [rowView setSpacing:10];

            NSTextField* nameLabel = [[NSTextField alloc] initWithFrame:NSMakeRect(0, 0, 180, 22)];
            [nameLabel setStringValue:[NSString stringWithUTF8String:name_buffer]];
            [nameLabel setBezeled:NO];
            [nameLabel setDrawsBackground:NO];
            [nameLabel setEditable:NO];
            [nameLabel setSelectable:NO];
            [nameLabel setAlignment:NSTextAlignmentRight];

            NSSlider* slider = [[NSSlider alloc] initWithFrame:NSMakeRect(0, 0, 220, 22)];
            [slider setMinValue:info.minValue];
            [slider setMaxValue:info.maxValue];
            AudioUnitParameterValue currentValue = info.defaultValue;
            AudioUnitGetParameter(audio_unit, param_id, kAudioUnitScope_Global, 0, &currentValue);
            [slider setDoubleValue:currentValue];

            NSTextField* valueLabel = [[NSTextField alloc] initWithFrame:NSMakeRect(0, 0, 72, 22)];
            [valueLabel setStringValue:[NSString stringWithFormat:@"%.2f", currentValue]];
            [valueLabel setBezeled:NO];
            [valueLabel setDrawsBackground:NO];
            [valueLabel setEditable:NO];
            [valueLabel setSelectable:NO];

            RackAUSliderTarget* target = [[RackAUSliderTarget alloc] init];
            target.audioUnit = audio_unit;
            target.parameterID = param_id;
            target.valueLabel = valueLabel;
            [slider setTarget:target];
            [slider setAction:@selector(sliderChanged:)];
            [targets addObject:target];

            [rowView addView:nameLabel inGravity:NSStackViewGravityLeading];
            [rowView addView:slider inGravity:NSStackViewGravityLeading];
            [rowView addView:valueLabel inGravity:NSStackViewGravityLeading];
            [stackView addView:rowView inGravity:NSStackViewGravityTop];
        }

        free(param_ids);
        NSSize contentSize = [stackView fittingSize];
        if (contentSize.width < 520) contentSize.width = 520;
        if (contentSize.height < 160) contentSize.height = 160;
        [stackView setFrameSize:contentSize];
        if (out_targets) *out_targets = targets;
        return stackView;
    }
}

// ============================================================================
// AUv2 Cocoa UI Loading (AUCocoaUIBase protocol — live connected to audio_unit)
// ============================================================================

static NSView* try_load_auv2_cocoa_gui(AudioComponentInstance audio_unit, id __strong* out_factory) {
    // NOTE: Do NOT wrap return/out_factory assignment in an inner @autoreleasepool, or ARC's
    // autorelease pool drain can free the factory/view before the caller retains them!
    UInt32 dataSize = 0;
    Boolean writable = false;
    OSStatus status = AudioUnitGetPropertyInfo(
        audio_unit,
        kAudioUnitProperty_CocoaUI,
        kAudioUnitScope_Global,
        0,
        &dataSize,
        &writable
    );
    if (status != noErr || dataSize < sizeof(AudioUnitCocoaViewInfo)) {
        return nil;
    }

    AudioUnitCocoaViewInfo* viewInfo = (AudioUnitCocoaViewInfo*)calloc(1, dataSize);
    if (!viewInfo) {
        return nil;
    }

    NSView* auView = nil;
    id factoryRetained = nil;
    size_t classCount = (dataSize > sizeof(CFURLRef))
        ? ((dataSize - sizeof(CFURLRef)) / sizeof(CFStringRef))
        : 0;

    @try {
        status = AudioUnitGetProperty(
            audio_unit,
            kAudioUnitProperty_CocoaUI,
            kAudioUnitScope_Global,
            0,
            viewInfo,
            &dataSize
        );
        if (status != noErr || viewInfo->mCocoaAUViewBundleLocation == NULL || classCount == 0) {
            return nil;
        }

        NSURL* bundleURL = (__bridge NSURL*)viewInfo->mCocoaAUViewBundleLocation;
        NSBundle* viewBundle = [NSBundle bundleWithURL:bundleURL];
        if (viewBundle == nil) {
            return nil;
        }
        if (![viewBundle isLoaded]) {
            NSError* loadErr = nil;
            [viewBundle loadAndReturnError:&loadErr];
        }

        for (size_t i = 0; i < classCount; i++) {
            CFStringRef cfClass = viewInfo->mCocoaAUViewClass[i];
            if (cfClass == NULL) continue;

            NSString* className = (__bridge NSString*)cfClass;
            Class factoryClass = [viewBundle classNamed:className];
            if (factoryClass == nil) {
                factoryClass = NSClassFromString(className);
            }
            if (factoryClass == nil) continue;

            if ([factoryClass conformsToProtocol:@protocol(AUCocoaUIBase)] ||
                [factoryClass instancesRespondToSelector:@selector(uiViewForAudioUnit:withSize:)]) {
                id<AUCocoaUIBase> factory = [[factoryClass alloc] init];
                if (factory != nil && [(id)factory respondsToSelector:@selector(uiViewForAudioUnit:withSize:)]) {
                    NSView* created = [factory uiViewForAudioUnit:audio_unit withSize:NSMakeSize(800, 560)];
                    if (created != nil) {
                        auView = created;
                        factoryRetained = factory;
                        break;
                    }
                }
            }
        }
    }
    @catch (NSException* ex) {
        NSLog(@"[RigBuilder] AUv2 CocoaUI exception: %@", ex);
        auView = nil;
        factoryRetained = nil;
    }
    @finally {
        if (viewInfo->mCocoaAUViewBundleLocation != NULL) {
            CFRelease(viewInfo->mCocoaAUViewBundleLocation);
        }
        for (size_t i = 0; i < classCount; i++) {
            if (viewInfo->mCocoaAUViewClass[i] != NULL) {
                CFRelease(viewInfo->mCocoaAUViewClass[i]);
            }
        }
        free(viewInfo);
    }

    if (out_factory) {
        *out_factory = factoryRetained;
    }
    return auView;
}

// ============================================================================
// AUv3 Live ViewController Loading (kAudioUnitProperty_RequestViewController)
// Connects directly to OUR active AudioComponentInstance (no second instance!)
// ============================================================================

static void try_load_live_auv3_vc(
    AudioComponentInstance audio_unit,
    void (^completion)(AUViewControllerBase* _Nullable viewController)
) {
    @autoreleasepool {
        __block BOOL completed = NO;
        void (^reqBlock)(AUViewControllerBase* _Nullable) = ^(AUViewControllerBase* _Nullable vc) {
            dispatch_block_t deliver = ^{
                if (completed) return;
                completed = YES;
                completion(vc);
            };
            if ([NSThread isMainThread]) {
                deliver();
            } else {
                dispatch_async(dispatch_get_main_queue(), deliver);
            }
        };

        OSStatus st = AudioUnitSetProperty(
            audio_unit,
            kAudioUnitProperty_RequestViewController,
            kAudioUnitScope_Global,
            0,
            &reqBlock,
            sizeof(reqBlock)
        );
        if (st != noErr) {
            if (!completed) {
                completed = YES;
                completion(nil);
            }
        }
    }
}

static NSView* create_apple_generic_view(AudioComponentInstance audio_unit) {
    @try {
        AUGenericView* gv = [[AUGenericView alloc] initWithAudioUnit:audio_unit];
        if (gv != nil) {
            gv.showsExpertParameters = YES;
            NSSize sz = gv.frame.size;
            if (sz.width < 520) sz.width = 520;
            if (sz.height < 220) sz.height = 220;
            [gv setFrameSize:sz];
            return gv;
        }
    }
    @catch (NSException* ex) {
        NSLog(@"[RigBuilder] AUGenericView exception: %@", ex);
    }
    return nil;
}

static NSSize compute_best_view_size(NSViewController* vc, NSView* view) {
    NSSize sz = NSZeroSize;
    if (vc != nil) {
        NSSize pref = vc.preferredContentSize;
        if (pref.width >= 120 && pref.height >= 80) {
            sz = pref;
        }
    }
    if ((sz.width < 120 || sz.height < 80) && view != nil) {
        NSSize f = view.frame.size;
        if (f.width >= 120 && f.height >= 80) {
            sz = f;
        }
    }
    if ((sz.width < 120 || sz.height < 80) && view != nil) {
        NSSize fit = view.fittingSize;
        if (fit.width >= 120 && fit.height >= 80) {
            sz = fit;
        }
    }
    if (sz.width < 120 || sz.height < 80) {
        sz = NSMakeSize(800, 560);
    }
    // Clamp to visible screen bounds so giant generic views fit on screen
    NSScreen* screen = [NSScreen mainScreen];
    if (screen != nil) {
        NSRect vis = screen.visibleFrame;
        if (sz.width > vis.size.width * 0.92) sz.width = vis.size.width * 0.92;
        if (sz.height > vis.size.height * 0.88) sz.height = vis.size.height * 0.88;
    }
    return sz;
}

// ============================================================================
// Public C API
// ============================================================================

extern "C" {

void rack_au_gui_create_async(
    RackAUPlugin* plugin,
    RackAUGuiCallback callback,
    void* user_data
) {
    if (!plugin || !callback) {
        if (callback) {
            callback(user_data, NULL, RACK_AU_ERROR_INVALID_PARAM);
        }
        return;
    }

    AudioComponentInstance audio_unit = rack_au_plugin_get_audio_unit(plugin);
    if (audio_unit == NULL) {
        callback(user_data, NULL, RACK_AU_ERROR_INVALID_PARAM);
        return;
    }

    dispatch_block_t runOnMain = ^{
        @autoreleasepool {
            // 1. Try AUv2 CocoaUI FIRST — synchronous, bound directly to our live audio_unit,
            //    and used by almost all macOS AUv2 plugins (UAD, FabFilter, Melda, Neural DSP, etc.).
            id factory = nil;
            NSView* auv2_view = try_load_auv2_cocoa_gui(audio_unit, &factory);
            if (auv2_view != nil) {
                RackAUGui* gui = new RackAUGui();
                gui->audio_unit = audio_unit;
                gui->view = auv2_view;
                gui->cocoa_factory = factory;
                callback(user_data, gui, RACK_AU_OK);
                return;
            }

            // 2. Try live AUv3 ViewController on our active audio_unit instance.
            try_load_live_auv3_vc(audio_unit, ^(AUViewControllerBase* _Nullable vc) {
                if (vc != nil && vc.view != nil) {
                    RackAUGui* gui = new RackAUGui();
                    gui->audio_unit = audio_unit;
                    gui->view_controller = vc;
                    gui->view = vc.view;
                    callback(user_data, gui, RACK_AU_OK);
                    return;
                }

                // 3. Fallback to Apple's native AUGenericView (clean scrollable Apple parameter UI)
                NSView* appleGeneric = create_apple_generic_view(audio_unit);
                if (appleGeneric != nil) {
                    RackAUGui* gui = new RackAUGui();
                    gui->audio_unit = audio_unit;
                    gui->view = appleGeneric;
                    gui->is_generic_fallback = true;
                    callback(user_data, gui, RACK_AU_OK);
                    return;
                }

                // 4. Final fallback: simple native slider stack
                NSMutableArray* targets = nil;
                NSView* fallback = create_generic_ui(audio_unit, &targets);
                RackAUGui* gui = new RackAUGui();
                gui->audio_unit = audio_unit;
                gui->view = fallback;
                gui->slider_targets = targets;
                gui->is_generic_fallback = true;
                callback(user_data, gui, RACK_AU_OK);
            });
        }
    };

    if ([NSThread isMainThread]) {
        runOnMain();
    } else {
        dispatch_async(dispatch_get_main_queue(), runOnMain);
    }
}

void rack_au_gui_destroy(RackAUGui* gui) {
    if (!gui) return;

    dispatch_block_t cleanup = ^{
        @autoreleasepool {
            @try {
                if (gui->observing_frame && gui->delegate != nil) {
                    [[NSNotificationCenter defaultCenter] removeObserver:gui->delegate];
                    gui->observing_frame = false;
                }
                if (gui->delegate != nil) {
                    gui->delegate.hostWindow = nil;
                    gui->delegate.pluginView = nil;
                }
                if (gui->window != nil) {
                    [gui->window setDelegate:nil];
                    [gui->window orderOut:nil];
                    [gui->window setContentViewController:nil];
                    [gui->window setContentView:nil];
                    [gui->window close];
                    gui->window = nil;
                }
                if (gui->view != nil && gui->view_controller == nil && gui->view.superview != nil) {
                    [gui->view removeFromSuperview];
                }
                gui->view_controller = nil;
                gui->view = nil;
                gui->cocoa_factory = nil;
                gui->slider_targets = nil;
                gui->delegate = nil;
            }
            @catch (NSException* ex) {
                NSLog(@"[RigBuilder] AU GUI destroy exception: %@", ex);
            }
            delete gui;
        }
    };

    if ([NSThread isMainThread]) {
        cleanup();
    } else {
        dispatch_sync(dispatch_get_main_queue(), cleanup);
    }
}

void* rack_au_gui_get_view(RackAUGui* gui) {
    if (!gui) return NULL;
    return (__bridge void*)gui->view;
}

int rack_au_gui_get_size(RackAUGui* gui, float* width, float* height) {
    if (!gui || !gui->view || !width || !height) {
        return RACK_AU_ERROR_INVALID_PARAM;
    }

    __block NSSize sz = NSZeroSize;
    dispatch_block_t readSize = ^{
        sz = compute_best_view_size(gui->view_controller, gui->view);
    };
    if ([NSThread isMainThread]) {
        readSize();
    } else {
        dispatch_sync(dispatch_get_main_queue(), readSize);
    }

    *width = (float)sz.width;
    *height = (float)sz.height;
    return RACK_AU_OK;
}

int rack_au_gui_show_window(RackAUGui* gui, const char* title) {
    if (!gui || (!gui->view && !gui->view_controller)) {
        return RACK_AU_ERROR_INVALID_PARAM;
    }

    NSString* windowTitle = (title != NULL && title[0] != '\0')
        ? [NSString stringWithUTF8String:title]
        : @"AudioUnit Plugin";

    dispatch_block_t showBlock = ^{
        @autoreleasepool {
            @try {
                if (gui->window == nil) {
                    NSSize viewSize = compute_best_view_size(gui->view_controller, gui->view);
                    NSWindowStyleMask style = NSWindowStyleMaskTitled
                                            | NSWindowStyleMaskClosable
                                            | NSWindowStyleMaskMiniaturizable
                                            | NSWindowStyleMaskResizable;

                    NSWindow* win = [[NSWindow alloc] initWithContentRect:NSMakeRect(120, 120, viewSize.width, viewSize.height)
                                                                styleMask:style
                                                                  backing:NSBackingStoreBuffered
                                                                    defer:NO];
                    // Critical: prevent AppKit from freeing NSWindow when user clicks red X!
                    [win setReleasedWhenClosed:NO];
                    [win setBackgroundColor:[NSColor colorWithRed:0.055 green:0.059 blue:0.067 alpha:1.0]];

                    RackAUWindowDelegate* del = [[RackAUWindowDelegate alloc] init];
                    del.hostWindow = win;
                    del.pluginView = gui->view;
                    [win setDelegate:del];
                    gui->delegate = del;

                    if (gui->view_controller != nil) {
                        [win setContentViewController:gui->view_controller];
                        [win setContentSize:viewSize];
                    } else if (gui->view != nil) {
                        // Wrap AUGenericView in a scroll view if it's taller than the window
                        if ([gui->view isKindOfClass:[AUGenericView class]] && gui->view.frame.size.height > viewSize.height) {
                            NSScrollView* scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(0, 0, viewSize.width, viewSize.height)];
                            [scroll setHasVerticalScroller:YES];
                            [scroll setHasHorizontalScroller:YES];
                            [scroll setAutoresizingMask:NSViewWidthSizable | NSViewHeightSizable];
                            [scroll setDocumentView:gui->view];
                            [win setContentView:scroll];
                        } else {
                            [gui->view setFrameOrigin:NSZeroPoint];
                            if (gui->view.frame.size.width < 120 || gui->view.frame.size.height < 80) {
                                [gui->view setFrameSize:viewSize];
                            }
                            [win setContentView:gui->view];
                            [gui->view setPostsFrameChangedNotifications:YES];
                            [[NSNotificationCenter defaultCenter] addObserver:del
                                                                     selector:@selector(pluginViewFrameDidChange:)
                                                                         name:NSViewFrameDidChangeNotification
                                                                       object:gui->view];
                            gui->observing_frame = true;
                        }
                    }

                    gui->window = win;
                }

                [gui->window setTitle:windowTitle];
                if (!gui->shown_once) {
                    [gui->window center];
                    gui->shown_once = true;
                }
                [gui->window makeKeyAndOrderFront:nil];
                [gui->window displayIfNeeded];
                [NSApp activateIgnoringOtherApps:YES];
            }
            @catch (NSException* ex) {
                NSLog(@"[RigBuilder] AU show_window exception: %@", ex);
            }
        }
    };

    if ([NSThread isMainThread]) {
        showBlock();
    } else {
        dispatch_sync(dispatch_get_main_queue(), showBlock);
    }

    return RACK_AU_OK;
}

int rack_au_gui_hide_window(RackAUGui* gui) {
    if (!gui) return RACK_AU_ERROR_INVALID_PARAM;

    dispatch_block_t hideBlock = ^{
        if (gui->window != nil) {
            [gui->window orderOut:nil];
        }
    };
    if ([NSThread isMainThread]) {
        hideBlock();
    } else {
        dispatch_sync(dispatch_get_main_queue(), hideBlock);
    }
    return RACK_AU_OK;
}

typedef struct {
    int32_t has_window;
    int32_t has_view;
    int32_t is_visible;
    int32_t is_generic_fallback;
    float width;
    float height;
    int32_t subview_count;
    int32_t has_layer;
    int32_t distinct_colors;
} RackGuiInspect;

static void count_subviews_and_layers(NSView* v, int32_t* count, int32_t* has_layer) {
    if (!v) return;
    if (v.layer != nil || v.wantsLayer) {
        *has_layer = 1;
    }
    NSArray<NSView*>* subs = [v subviews];
    for (NSView* s in subs) {
        *count += 1;
        count_subviews_and_layers(s, count, has_layer);
    }
}

void rack_inspect_nswindow_and_view(NSWindow* win, NSView* view, int32_t is_generic, RackGuiInspect* out) {
    if (!out) return;
    memset(out, 0, sizeof(*out));
    out->is_generic_fallback = is_generic;
    if (win != nil) {
        out->has_window = 1;
        out->is_visible = [win isVisible] ? 1 : 0;
    }
    NSView* target = (win != nil && win.contentView != nil) ? win.contentView : view;
    if (target != nil) {
        out->has_view = 1;
        NSRect b = target.bounds;
        out->width = (float)b.size.width;
        out->height = (float)b.size.height;
        count_subviews_and_layers(target, &out->subview_count, &out->has_layer);

        // Sample rendered pixels across a 24x24 grid to detect truly blank single-color views
        if (b.size.width >= 16 && b.size.height >= 16) {
            @try {
                [target displayIfNeeded];
                NSBitmapImageRep* rep = [target bitmapImageRepForCachingDisplayInRect:b];
                if (rep != nil) {
                    [target cacheDisplayInRect:b toBitmapImageRep:rep];
                    NSInteger pw = rep.pixelsWide;
                    NSInteger ph = rep.pixelsHigh;
                    if (pw > 0 && ph > 0) {
                        uint8_t seen[4096];
                        memset(seen, 0, sizeof(seen));
                        int32_t unique = 0;
                        for (int gy = 1; gy < 24; gy++) {
                            NSInteger y = (ph * gy) / 24;
                            for (int gx = 1; gx < 24; gx++) {
                                NSInteger x = (pw * gx) / 24;
                                NSColor* c = [[rep colorAtX:x y:y] colorUsingColorSpace:[NSColorSpace sRGBColorSpace]];
                                if (!c) continue;
                                int r = (int)(c.redComponent * 15.0 + 0.5) & 0xF;
                                int g = (int)(c.greenComponent * 15.0 + 0.5) & 0xF;
                                int bl = (int)(c.blueComponent * 15.0 + 0.5) & 0xF;
                                int key = (r << 8) | (g << 4) | bl;
                                if (!seen[key]) {
                                    seen[key] = 1;
                                    unique++;
                                }
                            }
                        }
                        out->distinct_colors = unique;
                    }
                }
            }
            @catch (NSException* /*ex*/) {
                // GPU-only views may refuse CPU bitmap caching
            }
        }
    }
}

void rack_macos_app_init(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
    }
}

void rack_macos_pump_runloop(double seconds) {
    @autoreleasepool {
        NSDate* until = [NSDate dateWithTimeIntervalSinceNow:seconds];
        while ([until timeIntervalSinceNow] > 0) {
            NSEvent* ev = [NSApp nextEventMatchingMask:NSEventMaskAny
                                             untilDate:[NSDate dateWithTimeIntervalSinceNow:0.015]
                                                inMode:NSDefaultRunLoopMode
                                               dequeue:YES];
            if (ev != nil) {
                [NSApp sendEvent:ev];
            }
            [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode
                                     beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
        }
    }
}

int rack_au_gui_inspect(RackAUGui* gui, RackGuiInspect* out) {
    if (!gui || !out) return RACK_AU_ERROR_INVALID_PARAM;
    dispatch_block_t block = ^{
        @autoreleasepool {
            rack_inspect_nswindow_and_view(gui->window, gui->view, gui->is_generic_fallback ? 1 : 0, out);
        }
    };
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
    return RACK_AU_OK;
}

} // extern "C"
