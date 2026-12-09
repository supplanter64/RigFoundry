#if defined(__linux__)

#include "rack_vst3.h"
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <fcntl.h>
#include <future>
#include <mutex>
#include <poll.h>
#include <string>
#include <thread>
#include <unistd.h>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

// Internal accessor from vst3_instance.cpp
IEditController* rack_vst3_internal_get_controller(RackVST3Plugin* plugin);

// ============================================================================
// Minimal dynamic libX11.so.6 loader (avoids hard-linking X11 for headless builds)
// ============================================================================

struct X11Display;
using X11Window = unsigned long;
using X11Atom = unsigned long;
using X11Status = int;
using X11Bool = int;

struct X11ConfigureEvent {
    int type;
    unsigned long serial;
    X11Bool send_event;
    X11Display* display;
    X11Window event;
    X11Window window;
    int x;
    int y;
    int width;
    int height;
    int border_width;
    X11Window above;
    X11Bool override_redirect;
};

struct X11ClientMessageEvent {
    int type;
    unsigned long serial;
    X11Bool send_event;
    X11Display* display;
    X11Window window;
    X11Atom message_type;
    int format;
    union {
        char b[20];
        short s[10];
        long l[5];
    } data;
};

union X11Event {
    int type;
    X11ConfigureEvent xconfigure;
    X11ClientMessageEvent xclient;
    long pad[24];
};

static constexpr long X11_EXPOSURE_MASK = (1L << 15);
static constexpr long X11_STRUCTURE_NOTIFY_MASK = (1L << 17);
static constexpr long X11_FOCUS_CHANGE_MASK = (1L << 21);
static constexpr int X11_CONFIGURE_NOTIFY = 22;
static constexpr int X11_CLIENT_MESSAGE = 33;
static constexpr int X11_PROP_MODE_REPLACE = 0;

struct X11Api {
    void* handle = nullptr;
    X11Status (*XInitThreads)() = nullptr;
    X11Display* (*XOpenDisplay)(const char*) = nullptr;
    int (*XCloseDisplay)(X11Display*) = nullptr;
    int (*XDefaultScreen)(X11Display*) = nullptr;
    X11Window (*XRootWindow)(X11Display*, int) = nullptr;
    unsigned long (*XBlackPixel)(X11Display*, int) = nullptr;
    int (*XConnectionNumber)(X11Display*) = nullptr;
    X11Window (*XCreateSimpleWindow)(
        X11Display*, X11Window, int, int, unsigned int, unsigned int,
        unsigned int, unsigned long, unsigned long) = nullptr;
    int (*XDestroyWindow)(X11Display*, X11Window) = nullptr;
    int (*XSelectInput)(X11Display*, X11Window, long) = nullptr;
    X11Atom (*XInternAtom)(X11Display*, const char*, X11Bool) = nullptr;
    X11Status (*XSetWMProtocols)(X11Display*, X11Window, X11Atom*, int) = nullptr;
    int (*XStoreName)(X11Display*, X11Window, const char*) = nullptr;
    int (*XChangeProperty)(
        X11Display*, X11Window, X11Atom, X11Atom, int, int,
        const unsigned char*, int) = nullptr;
    int (*XMapRaised)(X11Display*, X11Window) = nullptr;
    int (*XUnmapWindow)(X11Display*, X11Window) = nullptr;
    int (*XResizeWindow)(X11Display*, X11Window, unsigned int, unsigned int) = nullptr;
    int (*XFlush)(X11Display*) = nullptr;
    int (*XSync)(X11Display*, X11Bool) = nullptr;
    int (*XPending)(X11Display*) = nullptr;
    int (*XNextEvent)(X11Display*, X11Event*) = nullptr;

    bool valid = false;

    static const X11Api* get() {
        static X11Api api = load();
        return api.valid ? &api : nullptr;
    }

private:
    template <typename Fn>
    static bool sym(void* h, const char* name, Fn& out) {
        out = reinterpret_cast<Fn>(dlsym(h, name));
        return out != nullptr;
    }

    static X11Api load() {
        X11Api a;
        a.handle = dlopen("libX11.so.6", RTLD_LAZY | RTLD_LOCAL);
        if (!a.handle) {
            a.handle = dlopen("libX11.so", RTLD_LAZY | RTLD_LOCAL);
        }
        if (!a.handle) {
            return a;
        }
        bool ok = true;
        ok &= sym(a.handle, "XInitThreads", a.XInitThreads);
        ok &= sym(a.handle, "XOpenDisplay", a.XOpenDisplay);
        ok &= sym(a.handle, "XCloseDisplay", a.XCloseDisplay);
        ok &= sym(a.handle, "XDefaultScreen", a.XDefaultScreen);
        ok &= sym(a.handle, "XRootWindow", a.XRootWindow);
        ok &= sym(a.handle, "XBlackPixel", a.XBlackPixel);
        ok &= sym(a.handle, "XConnectionNumber", a.XConnectionNumber);
        ok &= sym(a.handle, "XCreateSimpleWindow", a.XCreateSimpleWindow);
        ok &= sym(a.handle, "XDestroyWindow", a.XDestroyWindow);
        ok &= sym(a.handle, "XSelectInput", a.XSelectInput);
        ok &= sym(a.handle, "XInternAtom", a.XInternAtom);
        ok &= sym(a.handle, "XSetWMProtocols", a.XSetWMProtocols);
        ok &= sym(a.handle, "XStoreName", a.XStoreName);
        ok &= sym(a.handle, "XChangeProperty", a.XChangeProperty);
        ok &= sym(a.handle, "XMapRaised", a.XMapRaised);
        ok &= sym(a.handle, "XUnmapWindow", a.XUnmapWindow);
        ok &= sym(a.handle, "XResizeWindow", a.XResizeWindow);
        ok &= sym(a.handle, "XFlush", a.XFlush);
        ok &= sym(a.handle, "XSync", a.XSync);
        ok &= sym(a.handle, "XPending", a.XPending);
        ok &= sym(a.handle, "XNextEvent", a.XNextEvent);
        if (ok) {
            a.XInitThreads();
            a.valid = true;
        }
        return a;
    }
};

// ============================================================================
// IPlugFrame + Steinberg::Linux::IRunLoop implementation
// ============================================================================

struct RackVST3Gui;

struct GuiCommand {
    enum class Kind { Show, Hide, Resize, Destroy };
    Kind kind;
    std::string title;
    int width = 0;
    int height = 0;
};

struct FdEntry {
    Linux::FileDescriptor fd;
    Linux::IEventHandler* handler;
};

struct TimerEntry {
    Linux::ITimerHandler* handler;
    uint64_t interval_ms;
    std::chrono::steady_clock::time_point next_fire;
};

class RackLinuxPlugFrame : public IPlugFrame, public Linux::IRunLoop {
public:
    explicit RackLinuxPlugFrame(RackVST3Gui* owner) : owner_(owner) {}

    tresult PLUGIN_API queryInterface(const TUID _iid, void** obj) override {
        if (!obj) return kInvalidArgument;
        if (FUnknownPrivate::iidEqual(_iid, FUnknown::iid) ||
            FUnknownPrivate::iidEqual(_iid, IPlugFrame::iid)) {
            addRef();
            *obj = static_cast<IPlugFrame*>(this);
            return kResultOk;
        }
        if (FUnknownPrivate::iidEqual(_iid, Linux::IRunLoop::iid)) {
            addRef();
            *obj = static_cast<Linux::IRunLoop*>(this);
            return kResultOk;
        }
        *obj = nullptr;
        return kNoInterface;
    }

    uint32 PLUGIN_API addRef() override { return ++ref_count_; }

    uint32 PLUGIN_API release() override {
        uint32 r = --ref_count_;
        if (r == 0) {
            delete this;
        }
        return r;
    }

    tresult PLUGIN_API resizeView(IPlugView* view, ViewRect* newSize) override;

    tresult PLUGIN_API registerEventHandler(
        Linux::IEventHandler* handler, Linux::FileDescriptor fd) override;
    tresult PLUGIN_API unregisterEventHandler(Linux::IEventHandler* handler) override;

    tresult PLUGIN_API registerTimer(
        Linux::ITimerHandler* handler, Linux::TimerInterval milliseconds) override;
    tresult PLUGIN_API unregisterTimer(Linux::ITimerHandler* handler) override;

    void detachOwner() {
        std::lock_guard<std::mutex> lk(mtx_);
        owner_ = nullptr;
    }

    void clearAllHandlers() {
        std::vector<Linux::IEventHandler*> fds_to_release;
        std::vector<Linux::ITimerHandler*> timers_to_release;
        {
            std::lock_guard<std::mutex> lk(mtx_);
            for (auto& e : fd_handlers_) {
                if (e.handler) fds_to_release.push_back(e.handler);
            }
            fd_handlers_.clear();
            for (auto& t : timers_) {
                if (t.handler) timers_to_release.push_back(t.handler);
            }
            timers_.clear();
        }
        for (auto* h : fds_to_release) h->release();
        for (auto* t : timers_to_release) t->release();
    }

    std::vector<FdEntry> snapshotFds() {
        std::lock_guard<std::mutex> lk(mtx_);
        std::vector<FdEntry> out = fd_handlers_;
        for (auto& e : out) {
            if (e.handler) e.handler->addRef();
        }
        return out;
    }

    int nextTimerTimeoutMs() {
        std::lock_guard<std::mutex> lk(mtx_);
        if (timers_.empty()) return 50;
        auto now = std::chrono::steady_clock::now();
        int best = 50;
        for (const auto& t : timers_) {
            auto diff = std::chrono::duration_cast<std::chrono::milliseconds>(t.next_fire - now).count();
            if (diff <= 0) return 0;
            if (diff < best) best = static_cast<int>(diff);
        }
        return best;
    }

    void dispatchDueTimers() {
        auto now = std::chrono::steady_clock::now();
        std::vector<Linux::ITimerHandler*> due;
        {
            std::lock_guard<std::mutex> lk(mtx_);
            for (auto& t : timers_) {
                if (now >= t.next_fire) {
                    t.next_fire = now + std::chrono::milliseconds(t.interval_ms);
                    if (t.handler) {
                        t.handler->addRef();
                        due.push_back(t.handler);
                    }
                }
            }
        }
        for (auto* h : due) {
            h->onTimer();
            h->release();
        }
    }

private:
    std::mutex mtx_;
    RackVST3Gui* owner_;
    std::vector<FdEntry> fd_handlers_;
    std::vector<TimerEntry> timers_;
    std::atomic<uint32> ref_count_{1};
};

struct RackVST3Gui {
    const X11Api* x11 = nullptr;
    IEditController* controller = nullptr;
    int wake_pipe[2] = {-1, -1};
    std::mutex cmd_mtx;
    std::vector<GuiCommand> cmds;
    std::thread ui_thread;
    std::atomic<bool> alive{false};
    std::thread::id ui_thread_id;

    // Owned and touched strictly on ui_thread
    X11Display* dpy = nullptr;
    X11Window window = 0;
    X11Atom wm_delete_atom = 0;
    X11Atom net_wm_name_atom = 0;
    X11Atom utf8_string_atom = 0;
    IPlugView* view = nullptr;
    RackLinuxPlugFrame* frame = nullptr;
    int cur_w = 800;
    int cur_h = 560;
    std::atomic<bool> visible{false};

    void wake() {
        if (wake_pipe[1] >= 0) {
            char b = 1;
            ssize_t r = write(wake_pipe[1], &b, 1);
            (void)r;
        }
    }

    void post(GuiCommand cmd) {
        {
            std::lock_guard<std::mutex> lk(cmd_mtx);
            cmds.push_back(std::move(cmd));
        }
        wake();
    }

    void applyWindowTitle(const std::string& title) {
        if (!dpy || !window || title.empty()) return;
        x11->XStoreName(dpy, window, title.c_str());
        if (net_wm_name_atom && utf8_string_atom) {
            x11->XChangeProperty(
                dpy,
                window,
                net_wm_name_atom,
                utf8_string_atom,
                8,
                X11_PROP_MODE_REPLACE,
                reinterpret_cast<const unsigned char*>(title.c_str()),
                static_cast<int>(title.size()));
        }
    }

    void runLoop(std::promise<bool> init_promise) {
        ui_thread_id = std::this_thread::get_id();

        const char* disp_env = std::getenv("DISPLAY");
        if (disp_env && disp_env[0] != '\0') {
            dpy = x11->XOpenDisplay(disp_env);
        } else {
            dpy = x11->XOpenDisplay(nullptr);
            if (!dpy) {
                dpy = x11->XOpenDisplay(":0");
            }
        }
        if (!dpy) {
            std::fprintf(stderr, "[RigBuilder] XOpenDisplay failed (is DISPLAY / XWayland running?)\n");
            init_promise.set_value(false);
            return;
        }

        view = controller->createView(ViewType::kEditor);
        if (!view) {
            x11->XCloseDisplay(dpy);
            dpy = nullptr;
            init_promise.set_value(false);
            return;
        }

        if (view->isPlatformTypeSupported(kPlatformTypeX11EmbedWindowID) != kResultTrue) {
            view->release();
            view = nullptr;
            x11->XCloseDisplay(dpy);
            dpy = nullptr;
            init_promise.set_value(false);
            return;
        }

        ViewRect rect{0, 0, 800, 560};
        if (view->getSize(&rect) != kResultOk ||
            (rect.right - rect.left) < 80 ||
            (rect.bottom - rect.top) < 60) {
            rect = ViewRect{0, 0, 800, 560};
        }
        cur_w = std::clamp(static_cast<int>(rect.right - rect.left), 120, 2200);
        cur_h = std::clamp(static_cast<int>(rect.bottom - rect.top), 80, 1300);

        int screen = x11->XDefaultScreen(dpy);
        X11Window root = x11->XRootWindow(dpy, screen);
        unsigned long black = x11->XBlackPixel(dpy, screen);

        window = x11->XCreateSimpleWindow(
            dpy, root, 120, 120,
            static_cast<unsigned int>(cur_w),
            static_cast<unsigned int>(cur_h),
            0, black, 0x0e0f12UL);

        if (!window) {
            view->release();
            view = nullptr;
            x11->XCloseDisplay(dpy);
            dpy = nullptr;
            init_promise.set_value(false);
            return;
        }

        x11->XSelectInput(dpy, window, X11_STRUCTURE_NOTIFY_MASK | X11_EXPOSURE_MASK | X11_FOCUS_CHANGE_MASK);
        wm_delete_atom = x11->XInternAtom(dpy, "WM_DELETE_WINDOW", 0);
        net_wm_name_atom = x11->XInternAtom(dpy, "_NET_WM_NAME", 0);
        utf8_string_atom = x11->XInternAtom(dpy, "UTF8_STRING", 0);
        if (wm_delete_atom) {
            x11->XSetWMProtocols(dpy, window, &wm_delete_atom, 1);
        }

        frame = new RackLinuxPlugFrame(this);
        view->setFrame(static_cast<IPlugFrame*>(frame));

        if (view->attached(reinterpret_cast<void*>(static_cast<uintptr_t>(window)), kPlatformTypeX11EmbedWindowID) != kResultOk) {
            view->setFrame(nullptr);
            frame->detachOwner();
            frame->clearAllHandlers();
            frame->release();
            frame = nullptr;
            view->release();
            view = nullptr;
            x11->XDestroyWindow(dpy, window);
            window = 0;
            x11->XCloseDisplay(dpy);
            dpy = nullptr;
            init_promise.set_value(false);
            return;
        }

        // Re-query dimensions after attached() — many JUCE/yabridge plugins report real size only once attached.
        ViewRect postRect{0, 0, cur_w, cur_h};
        if (view->getSize(&postRect) == kResultOk &&
            (postRect.right - postRect.left) >= 80 &&
            (postRect.bottom - postRect.top) >= 60) {
            int nw = std::clamp(static_cast<int>(postRect.right - postRect.left), 120, 2200);
            int nh = std::clamp(static_cast<int>(postRect.bottom - postRect.top), 80, 1300);
            if (nw != cur_w || nh != cur_h) {
                cur_w = nw;
                cur_h = nh;
                x11->XResizeWindow(dpy, window, static_cast<unsigned int>(cur_w), static_cast<unsigned int>(cur_h));
            }
        }
        ViewRect finalRect{0, 0, cur_w, cur_h};
        view->onSize(&finalRect);
        x11->XSync(dpy, 0);

        alive.store(true, std::memory_order_release);
        init_promise.set_value(true);

        int x11_fd = x11->XConnectionNumber(dpy);
        bool running = true;

        while (running) {
            // Drain pending X11 events before polling so buffered events don't stall
            while (x11->XPending(dpy) > 0) {
                X11Event ev{};
                x11->XNextEvent(dpy, &ev);
                if (ev.type == X11_CLIENT_MESSAGE) {
                    if (static_cast<X11Atom>(ev.xclient.data.l[0]) == wm_delete_atom) {
                        visible.store(false, std::memory_order_release);
                        x11->XUnmapWindow(dpy, window);
                        x11->XFlush(dpy);
                    }
                } else if (ev.type == X11_CONFIGURE_NOTIFY && ev.xconfigure.window == window) {
                    int nw = ev.xconfigure.width;
                    int nh = ev.xconfigure.height;
                    if (nw >= 80 && nh >= 60 && (nw != cur_w || nh != cur_h)) {
                        cur_w = nw;
                        cur_h = nh;
                        ViewRect vr{0, 0, cur_w, cur_h};
                        view->onSize(&vr);
                    }
                }
            }

            // Process queued control commands
            std::vector<GuiCommand> batch;
            {
                std::lock_guard<std::mutex> lk(cmd_mtx);
                batch.swap(cmds);
            }
            for (const auto& c : batch) {
                switch (c.kind) {
                    case GuiCommand::Kind::Show:
                        applyWindowTitle(c.title);
                        x11->XMapRaised(dpy, window);
                        x11->XFlush(dpy);
                        visible.store(true, std::memory_order_release);
                        break;
                    case GuiCommand::Kind::Hide:
                        visible.store(false, std::memory_order_release);
                        x11->XUnmapWindow(dpy, window);
                        x11->XFlush(dpy);
                        break;
                    case GuiCommand::Kind::Resize:
                        if (c.width >= 100 && c.height >= 80) {
                            cur_w = c.width;
                            cur_h = c.height;
                            x11->XResizeWindow(dpy, window, static_cast<unsigned int>(cur_w), static_cast<unsigned int>(cur_h));
                            x11->XFlush(dpy);
                        }
                        break;
                    case GuiCommand::Kind::Destroy:
                        running = false;
                        break;
                }
            }
            if (!running) break;

            // Fire any due IRunLoop timers
            frame->dispatchDueTimers();

            // Build pollfd set: wake_pipe + X11 fd + registered plugin FDs
            auto fds_snap = frame->snapshotFds();
            std::vector<struct pollfd> pfds;
            pfds.reserve(2 + fds_snap.size());
            pfds.push_back(pollfd{wake_pipe[0], POLLIN, 0});
            pfds.push_back(pollfd{x11_fd, POLLIN, 0});
            for (const auto& e : fds_snap) {
                pfds.push_back(pollfd{e.fd, POLLIN, 0});
            }

            int timeout_ms = frame->nextTimerTimeoutMs();
            int prc = poll(pfds.data(), static_cast<nfds_t>(pfds.size()), timeout_ms);

            if (prc > 0) {
                if (pfds[0].revents & POLLIN) {
                    char drain[64];
                    while (read(wake_pipe[0], drain, sizeof(drain)) > 0) {}
                }
                for (size_t i = 0; i < fds_snap.size(); ++i) {
                    if (pfds[2 + i].revents & (POLLIN | POLLERR | POLLHUP)) {
                        if (fds_snap[i].handler) {
                            fds_snap[i].handler->onFDIsSet(fds_snap[i].fd);
                        }
                    }
                }
            }

            for (auto& e : fds_snap) {
                if (e.handler) e.handler->release();
            }
        }

        // Strict teardown order: removed() -> setFrame(nullptr) -> release() -> XDestroyWindow -> XCloseDisplay
        alive.store(false, std::memory_order_release);
        x11->XUnmapWindow(dpy, window);
        x11->XFlush(dpy);
        if (view) {
            view->removed();
            view->setFrame(nullptr);
            view->release();
            view = nullptr;
        }
        if (frame) {
            frame->detachOwner();
            frame->clearAllHandlers();
            frame->release();
            frame = nullptr;
        }
        if (window) {
            x11->XDestroyWindow(dpy, window);
            window = 0;
        }
        if (dpy) {
            x11->XCloseDisplay(dpy);
            dpy = nullptr;
        }
    }
};

tresult PLUGIN_API RackLinuxPlugFrame::resizeView(IPlugView* view, ViewRect* newSize) {
    if (!view || !newSize) return kInvalidArgument;
    int w = std::clamp(static_cast<int>(newSize->right - newSize->left), 100, 2400);
    int h = std::clamp(static_cast<int>(newSize->bottom - newSize->top), 80, 1400);
    RackVST3Gui* ow = nullptr;
    {
        std::lock_guard<std::mutex> lk(mtx_);
        ow = owner_;
    }
    if (ow) {
        if (std::this_thread::get_id() == ow->ui_thread_id && ow->dpy && ow->window) {
            ow->cur_w = w;
            ow->cur_h = h;
            ow->x11->XResizeWindow(ow->dpy, ow->window, static_cast<unsigned int>(w), static_cast<unsigned int>(h));
            ow->x11->XFlush(ow->dpy);
        } else {
            GuiCommand cmd;
            cmd.kind = GuiCommand::Kind::Resize;
            cmd.width = w;
            cmd.height = h;
            ow->post(std::move(cmd));
        }
    }
    view->onSize(newSize);
    return kResultOk;
}

tresult PLUGIN_API RackLinuxPlugFrame::registerEventHandler(
    Linux::IEventHandler* handler, Linux::FileDescriptor fd) {
    if (!handler || fd < 0) return kInvalidArgument;
    RackVST3Gui* ow = nullptr;
    {
        std::lock_guard<std::mutex> lk(mtx_);
        handler->addRef();
        fd_handlers_.push_back(FdEntry{fd, handler});
        ow = owner_;
    }
    if (ow) ow->wake();
    return kResultOk;
}

tresult PLUGIN_API RackLinuxPlugFrame::unregisterEventHandler(Linux::IEventHandler* handler) {
    if (!handler) return kInvalidArgument;
    std::vector<Linux::IEventHandler*> removed;
    RackVST3Gui* ow = nullptr;
    {
        std::lock_guard<std::mutex> lk(mtx_);
        auto it = std::remove_if(fd_handlers_.begin(), fd_handlers_.end(), [&](const FdEntry& e) {
            if (e.handler == handler) {
                removed.push_back(e.handler);
                return true;
            }
            return false;
        });
        fd_handlers_.erase(it, fd_handlers_.end());
        ow = owner_;
    }
    for (auto* h : removed) h->release();
    if (ow) ow->wake();
    return kResultOk;
}

tresult PLUGIN_API RackLinuxPlugFrame::registerTimer(
    Linux::ITimerHandler* handler, Linux::TimerInterval milliseconds) {
    if (!handler) return kInvalidArgument;
    uint64_t interval = std::max<uint64_t>(static_cast<uint64_t>(milliseconds), 4);
    RackVST3Gui* ow = nullptr;
    {
        std::lock_guard<std::mutex> lk(mtx_);
        handler->addRef();
        timers_.push_back(TimerEntry{
            handler,
            interval,
            std::chrono::steady_clock::now() + std::chrono::milliseconds(interval),
        });
        ow = owner_;
    }
    if (ow) ow->wake();
    return kResultOk;
}

tresult PLUGIN_API RackLinuxPlugFrame::unregisterTimer(Linux::ITimerHandler* handler) {
    if (!handler) return kInvalidArgument;
    std::vector<Linux::ITimerHandler*> removed;
    RackVST3Gui* ow = nullptr;
    {
        std::lock_guard<std::mutex> lk(mtx_);
        auto it = std::remove_if(timers_.begin(), timers_.end(), [&](const TimerEntry& t) {
            if (t.handler == handler) {
                removed.push_back(t.handler);
                return true;
            }
            return false;
        });
        timers_.erase(it, timers_.end());
        ow = owner_;
    }
    for (auto* h : removed) h->release();
    if (ow) ow->wake();
    return kResultOk;
}

extern "C" {

RackVST3Gui* rack_vst3_gui_create(RackVST3Plugin* plugin) {
    if (!plugin) return nullptr;
    IEditController* controller = rack_vst3_internal_get_controller(plugin);
    if (!controller) return nullptr;

    const X11Api* x11 = X11Api::get();
    if (!x11) {
        std::fprintf(stderr, "[RigBuilder] libX11.so.6 not available; Linux VST3 GUI disabled\n");
        return nullptr;
    }

    auto* gui = new RackVST3Gui();
    gui->x11 = x11;
    gui->controller = controller;
    if (pipe2(gui->wake_pipe, O_CLOEXEC | O_NONBLOCK) != 0) {
        delete gui;
        return nullptr;
    }

    std::promise<bool> init_promise;
    auto init_future = init_promise.get_future();
    gui->ui_thread = std::thread([gui, p = std::move(init_promise)]() mutable {
        gui->runLoop(std::move(p));
    });

    bool ok = init_future.get();
    if (!ok) {
        if (gui->ui_thread.joinable()) {
            gui->ui_thread.join();
        }
        close(gui->wake_pipe[0]);
        close(gui->wake_pipe[1]);
        delete gui;
        return nullptr;
    }

    return gui;
}

int rack_vst3_gui_show_window(RackVST3Gui* gui, const char* title) {
    if (!gui || !gui->alive.load(std::memory_order_acquire)) {
        return RACK_VST3_ERROR_INVALID_PARAM;
    }
    gui->visible.store(true, std::memory_order_release);
    GuiCommand cmd;
    cmd.kind = GuiCommand::Kind::Show;
    if (title && title[0] != '\0') {
        cmd.title = title;
    }
    gui->post(std::move(cmd));
    return RACK_VST3_OK;
}

int rack_vst3_gui_hide_window(RackVST3Gui* gui) {
    if (!gui || !gui->alive.load(std::memory_order_acquire)) {
        return RACK_VST3_ERROR_INVALID_PARAM;
    }
    gui->visible.store(false, std::memory_order_release);
    GuiCommand cmd;
    cmd.kind = GuiCommand::Kind::Hide;
    gui->post(std::move(cmd));
    return RACK_VST3_OK;
}

int rack_vst3_gui_is_visible(RackVST3Gui* gui) {
    if (!gui) return 0;
    return (gui->alive.load(std::memory_order_acquire) && gui->visible.load(std::memory_order_acquire)) ? 1 : 0;
}

void rack_vst3_gui_destroy(RackVST3Gui* gui) {
    if (!gui) return;
    gui->visible.store(false, std::memory_order_release);
    GuiCommand cmd;
    cmd.kind = GuiCommand::Kind::Destroy;
    gui->post(std::move(cmd));
    if (gui->ui_thread.joinable()) {
        if (std::this_thread::get_id() == gui->ui_thread.get_id()) {
            gui->ui_thread.detach();
        } else {
            gui->ui_thread.join();
        }
    }
    if (gui->wake_pipe[0] >= 0) close(gui->wake_pipe[0]);
    if (gui->wake_pipe[1] >= 0) close(gui->wake_pipe[1]);
    delete gui;
}

} // extern "C"

#endif // __linux__
