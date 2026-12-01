/* A minimal xdotool replacement for the headless benchmark: keys, buttons
 * and pointer motion through XTest.  Build:
 *
 *   cc -O2 -o xtest tools/xtest.c -lX11 -lXtst
 *
 * It is used by tools/bench-headless.py to dismiss the account picker, to
 * accept the main menu keeping the game on the bot, and, with --drive, to
 * hold the accelerator while a run is recorded.
 */
#include <X11/Xlib.h>
#include <X11/extensions/XTest.h>
#include <X11/keysym.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static Display *dpy;

static KeySym parse_sym(const char *s) {
    KeySym sym = XStringToKeysym(s);
    if (sym == NoSymbol && strlen(s) == 1) sym = XStringToKeysym(s);
    return sym;
}

static void do_key(const char *name, int down) {
    KeySym sym = parse_sym(name);
    if (sym == NoSymbol) {
        fprintf(stderr, "unknown keysym: %s\n", name);
        exit(2);
    }
    KeyCode code = XKeysymToKeycode(dpy, sym);
    if (!code) {
        fprintf(stderr, "no keycode for %s\n", name);
        exit(2);
    }
    XTestFakeKeyEvent(dpy, code, down, CurrentTime);
    XFlush(dpy);
}

static void msleep(int ms) { usleep((useconds_t)ms * 1000); }

int main(int argc, char **argv) {
    dpy = XOpenDisplay(NULL);
    if (!dpy) {
        fprintf(stderr, "cannot open display\n");
        return 1;
    }
    int i = 1;
    while (i < argc) {
        const char *cmd = argv[i++];
        if (strcmp(cmd, "key") == 0) {
            const char *k = argv[i++];
            int hold = (i < argc) ? atoi(argv[i++]) : 60;
            do_key(k, 1);
            msleep(hold);
            do_key(k, 0);
        } else if (strcmp(cmd, "keydown") == 0) {
            do_key(argv[i++], 1);
        } else if (strcmp(cmd, "keyup") == 0) {
            do_key(argv[i++], 0);
        } else if (strcmp(cmd, "move") == 0) {
            int x = atoi(argv[i++]);
            int y = atoi(argv[i++]);
            XTestFakeMotionEvent(dpy, DefaultScreen(dpy), x, y, CurrentTime);
            XFlush(dpy);
        } else if (strcmp(cmd, "click") == 0) {
            int b = atoi(argv[i++]);
            int hold = (i < argc) ? atoi(argv[i++]) : 60;
            XTestFakeButtonEvent(dpy, b, 1, CurrentTime);
            msleep(hold);
            XTestFakeButtonEvent(dpy, b, 0, CurrentTime);
            XFlush(dpy);
        } else if (strcmp(cmd, "sleep") == 0) {
            msleep(atoi(argv[i++]));
        } else {
            fprintf(stderr, "unknown command: %s\n", cmd);
            return 2;
        }
    }
    XCloseDisplay(dpy);
    return 0;
}
