#include "rack_vst3.h"
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"

#import <AppKit/AppKit.h>
#include <atomic>
#include <dispatch/dispatch.h>

using namespace Steinberg;
using namespace Steinberg::Vst;

// Internal accessor from vst3_instance.cpp
IEditController* rack_vst3_internal_get_controller(RackVST3Plugin* plugin);

// IPlugFrame implementation so VST3 plugins can resize their own NSWindow
class RackVST3PlugFrame : public IPlugFrame {
public:
    explicit RackVST3PlugFrame(NSWindow* win) : window_(win), ref_count_(1) {}

    tresult PLUGIN_API queryInterface(const TUID _iid, void** obj) override {
        QUERY_INTERFACE(_iid, obj, FUnknown::iid, IPlugFrame)
        QUERY_INTERFACE(_iid, obj, IPlugFrame::iid, IPlugFrame)
        *obj = nullptr;
        return kNoInterface;
    }

    uint32 PLUGIN_API addRef() override { return ++ref_count_; }
    uint32 PLUGIN_API release() override {
        uint32 r = --ref_count_;
        if (r == 0) delete this;
        return r;
    }

    tresult PLUGIN_API resizeView(IPlugView* view, ViewRect* newSize) override {
        if (!view || !newSize || !window_) {
            return kInvalidArgument;
        }
        CGFloat w = (CGFloat)(newSize->right - newSize->left);
        CGFloat h = (CGFloat)(newSize->bottom - newSize->top);
        if (w < 100) w = 100;
        if (h < 80) h = 80;

        NSWindow* win = window_;
        dispatch_block_t resizeBlock = ^{
            [win setContentSize:NSMakeSize(w, h)];
            if (win.contentView) {
                [win.contentView setFrame:NSMakeRect(0, 0, w, h)];
            }
        };
        if ([NSThread isMainThread]) {
            resizeBlock();
        } else {
            dispatch_async(dispatch_get_main_queue(), resizeBlock);
        }
        view->onSize(newSize);
        return kResultOk;
    }

    void detachWindow() { window_ = nil; }

private:
    __weak NSWindow* window_;
    std::atomic<uint32> ref_count_;
};

@interface RackVST3WindowDelegate : NSObject <NSWindowDelegate>
@property (assign) IPlugView* plugView;
@property (assign) std::atomic<bool>* visibleFlag;
@end

@implementation RackVST3WindowDelegate
- (void)windowDidResize:(NSNotification*)notification {
    NSWindow* win = notification.object;
    if (!win || !self.plugView || !win.contentView) return;
    NSRect r = win.contentView.bounds;
    ViewRect vr;
    vr.left = 0;
    vr.top = 0;
    vr.right = (int32)r.size.width;
    vr.bottom = (int32)r.size.height;
    self.plugView->onSize(&vr);
}

- (BOOL)windowShouldClose:(NSWindow*)sender {
    // Hide instead of destroying so "Open Plugin UI" can reopen cleanly
    if (self.visibleFlag) {
        self.visibleFlag->store(false, std::memory_order_release);
    }
    [sender orderOut:nil];
    return NO;
}
@end

struct RackVST3Gui {
    IPlugView* view = nullptr;
    RackVST3PlugFrame* frame = nullptr;
    NSWindow* window = nil;
    NSView* container = nil;
    RackVST3WindowDelegate* delegate = nil;
    std::atomic<bool> visible{false};
    bool attached = false;
    bool shown_once = false;
};

extern "C" {

RackVST3Gui* rack_vst3_gui_create(RackVST3Plugin* plugin) {
    if (!plugin) return nullptr;
    IEditController* controller = rack_vst3_internal_get_controller(plugin);
    if (!controller) return nullptr;

    @autoreleasepool {
        @try {
            IPlugView* view = controller->createView(ViewType::kEditor);
            if (!view) return nullptr;

            if (view->isPlatformTypeSupported(kPlatformTypeNSView) != kResultTrue) {
                view->release();
                return nullptr;
            }

            ViewRect rect{0, 0, 800, 560};
            if (view->getSize(&rect) != kResultOk || (rect.right - rect.left) < 80 || (rect.bottom - rect.top) < 60) {
                rect = ViewRect{0, 0, 800, 560};
            }

            CGFloat w = (CGFloat)(rect.right - rect.left);
            CGFloat h = (CGFloat)(rect.bottom - rect.top);
            if (w > 1800) w = 1800;
            if (h > 1100) h = 1100;

            NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable;
            if (view->canResize() == kResultTrue) {
                style |= NSWindowStyleMaskResizable;
            }

            NSWindow* window = [[NSWindow alloc] initWithContentRect:NSMakeRect(120, 120, w, h)
                                                           styleMask:style
                                                             backing:NSBackingStoreBuffered
                                                               defer:NO];
            [window setReleasedWhenClosed:NO];
            [window setBackgroundColor:[NSColor colorWithRed:0.055 green:0.059 blue:0.067 alpha:1.0]];

            NSView* container = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, w, h)];
            [container setAutoresizingMask:NSViewWidthSizable | NSViewHeightSizable];
            [window setContentView:container];

            RackVST3WindowDelegate* delegate = [[RackVST3WindowDelegate alloc] init];
            delegate.plugView = view;
            [window setDelegate:delegate];

            RackVST3PlugFrame* plugFrame = new RackVST3PlugFrame(window);
            view->setFrame(plugFrame);

            if (view->attached((__bridge void*)container, kPlatformTypeNSView) != kResultOk) {
                view->setFrame(nullptr);
                plugFrame->detachWindow();
                plugFrame->release();
                view->release();
                [window setDelegate:nil];
                [window close];
                return nullptr;
            }

            // Re-query size after attached() — many JUCE/Melda/UAD VST3 plugins report real dimensions
            // only once attached and defer painting until onSize() is invoked!
            ViewRect postRect{0, 0, (int32)w, (int32)h};
            if (view->getSize(&postRect) == kResultOk &&
                (postRect.right - postRect.left) >= 80 &&
                (postRect.bottom - postRect.top) >= 60) {
                CGFloat nw = (CGFloat)(postRect.right - postRect.left);
                CGFloat nh = (CGFloat)(postRect.bottom - postRect.top);
                if (nw > 1800) nw = 1800;
                if (nh > 1100) nh = 1100;
                if (fabs(nw - w) > 1.0 || fabs(nh - h) > 1.0) {
                    w = nw;
                    h = nh;
                    [window setContentSize:NSMakeSize(w, h)];
                    [container setFrame:NSMakeRect(0, 0, w, h)];
                }
            }
            ViewRect finalRect{0, 0, (int32)w, (int32)h};
            view->onSize(&finalRect);

            RackVST3Gui* gui = new RackVST3Gui();
            gui->view = view;
            gui->frame = plugFrame;
            gui->window = window;
            gui->container = container;
            gui->delegate = delegate;
            gui->delegate.visibleFlag = &gui->visible;
            gui->attached = true;
            return gui;
        }
        @catch (NSException* ex) {
            NSLog(@"[RigBuilder] Exception creating VST3 GUI: %@ - %@", ex.name, ex.reason);
            return nullptr;
        }
    }
}

int rack_vst3_gui_show_window(RackVST3Gui* gui, const char* title) {
    if (!gui || !gui->window) return RACK_VST3_ERROR_INVALID_PARAM;
    @autoreleasepool {
        @try {
            if (title && title[0] != '\0') {
                [gui->window setTitle:[NSString stringWithUTF8String:title]];
            }
            if (!gui->shown_once) {
                [gui->window center];
                gui->shown_once = true;
            }
            [gui->window makeKeyAndOrderFront:nil];
            if (gui->container) {
                [gui->container setNeedsDisplay:YES];
            }
            [gui->window displayIfNeeded];
            [NSApp activateIgnoringOtherApps:YES];
        }
        @catch (NSException* ex) {
            NSLog(@"[RigBuilder] Exception showing VST3 GUI: %@ - %@", ex.name, ex.reason);
            return RACK_VST3_ERROR_GENERIC;
        }
    }
    gui->visible.store(true, std::memory_order_release);
    return RACK_VST3_OK;
}

int rack_vst3_gui_hide_window(RackVST3Gui* gui) {
    if (!gui || !gui->window) return RACK_VST3_ERROR_INVALID_PARAM;
    gui->visible.store(false, std::memory_order_release);
    @autoreleasepool {
        [gui->window orderOut:nil];
    }
    return RACK_VST3_OK;
}

int rack_vst3_gui_is_visible(RackVST3Gui* gui) {
    if (!gui) return 0;
    return gui->visible.load(std::memory_order_acquire) ? 1 : 0;
}

void rack_vst3_gui_destroy(RackVST3Gui* gui) {
    if (!gui) return;
    gui->visible.store(false, std::memory_order_release);
    auto cleanup = ^{
        @autoreleasepool {
            if (gui->delegate) {
                gui->delegate.plugView = nullptr;
                gui->delegate.visibleFlag = nullptr;
            }
            if (gui->window) {
                [gui->window setDelegate:nil];
                [gui->window orderOut:nil];
            }
            if (gui->view) {
                if (gui->attached) {
                    gui->view->removed();
                    gui->attached = false;
                }
                gui->view->setFrame(nullptr);
                gui->view->release();
                gui->view = nullptr;
            }
            if (gui->frame) {
                gui->frame->detachWindow();
                gui->frame->release();
                gui->frame = nullptr;
            }
            if (gui->window) {
                [gui->window close];
                gui->window = nil;
            }
            gui->container = nil;
            gui->delegate = nil;
            delete gui;
        }
    };
    if ([NSThread isMainThread]) {
        cleanup();
    } else if (NSApp != nil && [NSApp isRunning]) {
        // Ensure IPlugView::removed() completes strictly before IEditController::terminate()
        dispatch_sync(dispatch_get_main_queue(), cleanup);
    } else {
        dispatch_async(dispatch_get_main_queue(), cleanup);
    }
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

extern "C" void rack_inspect_nswindow_and_view(NSWindow* win, NSView* view, int32_t is_generic, RackGuiInspect* out);

int rack_vst3_gui_inspect(RackVST3Gui* gui, RackGuiInspect* out) {
    if (!gui || !out) return RACK_VST3_ERROR_INVALID_PARAM;
    @autoreleasepool {
        rack_inspect_nswindow_and_view(gui->window, gui->container, 0, out);
    }
    return RACK_VST3_OK;
}

} // extern "C"
