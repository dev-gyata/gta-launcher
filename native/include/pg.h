#ifndef PG_RUNTIME_H
#define PG_RUNTIME_H
#include <stdint.h>
#include <stdbool.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef void (*pg_log_fn)(const char *line, void *user);
/* Callback can arrive on any OS thread. Each line is owned until explicitly
 * released. Async Dart listeners must copy the line, then pg_free_log_line(line).
 * Callbacks should enqueue work; do not synchronously stop the runtime or change
 * its callback. Unregister, drain pending messages, then close the Dart listener. */
int32_t pg_set_log_callback(pg_log_fn fn, void *user);
void pg_free_log_line(const char *line);
uint64_t pg_pending_log_lines(void);
int32_t pg_start(const char *config_json);
int32_t pg_stop(void);
/* JSON pointer valid until the next pg_status call. */
const char *pg_status(void);
/* native_handle is CAMetalLayer* (Apple) or ANativeWindow* (Android).
 * Caller keeps it alive until pg_stop finishes. */
int32_t pg_attach_surface(void *native_handle, uint32_t w, uint32_t h);
void pg_set_suspended(bool suspended);
/* The surface is going away: returns once the runtime no longer presents to it. */
void pg_detach_surface(void);
/* Input of the game view. They return -1 until the game has published its input block.
 * code: DOM KeyboardEvent.code ("KeyW", "ShiftLeft"); text: the UTF-16 unit the press typed, or 0. */
int32_t pg_key(const char *code, bool pressed, uint32_t text);
/* button: 0 left, 1 right, 2 middle, 3 back, 4 forward. */
int32_t pg_mouse_button(uint32_t button, bool pressed);
/* Position in back-buffer pixels, or a movement when relative (captured pointer). */
int32_t pg_mouse_move(double x, double y, bool relative);
int32_t pg_mouse_wheel(double notches);
int32_t pg_set_pointer_locked(bool locked);
int32_t pg_set_focus(bool focused);
/* The start-mode choice after the start: 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on env_test. */
int32_t pg_set_start_mode(uint32_t mode);
#ifdef __cplusplus
}
#endif
#endif
