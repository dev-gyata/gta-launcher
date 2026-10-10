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
#ifdef __cplusplus
}
#endif
#endif
