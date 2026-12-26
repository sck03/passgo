#ifndef PASSGO_H
#define PASSGO_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
intptr_t pg_fetch_profile(const uint8_t *url, size_t len, uint8_t *out, size_t capacity);
intptr_t pg_decode_qr(const uint8_t *data, size_t len, size_t width, size_t height, uint8_t *out, size_t capacity);
intptr_t pg_import_profile(const uint8_t *path, size_t path_len, const uint8_t *data, size_t len,
    const uint8_t *expected, size_t expected_len, const uint8_t *candidate, size_t candidate_len,
    uint8_t *out, size_t capacity);
/* All buffers belong to the caller. No allocation crosses this ABI.
 * Negative result: -1 invalid/stopped, -2 bounded queue busy, -3 small output.
 * Call on worker threads. Only one positive session handle per process.
 * Stop OS packet capture before pg_stop; stop must succeed before restart. */
int64_t pg_start(const uint8_t *path, size_t path_len, const uint8_t *credentials, size_t credentials_len);
intptr_t pg_stop(uint64_t handle);
intptr_t pg_input(uint64_t handle, const uint8_t *packet, size_t len);
intptr_t pg_output(uint64_t handle, uint8_t *packet, size_t capacity);
/* Up to 16 packets / 65536 bytes, each prefixed by a big-endian uint16 length.
 * Input returns consumed bytes, including queue-pressure drops; never replay.
 * Output capacity must be 9002..65536. */
intptr_t pg_input_batch(uint64_t handle, const uint8_t *packets, size_t len);
intptr_t pg_output_batch(uint64_t handle, uint8_t *packets, size_t capacity);
intptr_t pg_settings(uint64_t handle, uint8_t *out, size_t capacity);
intptr_t pg_command(uint64_t handle, const uint8_t *request, size_t len, uint8_t *out, size_t capacity);
intptr_t pg_control_kind(const uint8_t *name, size_t len);
intptr_t pg_protocol_catalog(uint8_t *out, size_t capacity);
intptr_t pg_control_validate(const uint8_t *request, size_t request_len, const uint8_t *reply, size_t reply_len, uint8_t *out, size_t capacity);
intptr_t pg_network_changed(uint64_t handle);
/* 0 normal, 1 warning, 2 critical; stale handles have no effect. */
intptr_t pg_memory_pressure(uint64_t handle, uint8_t level);
intptr_t pg_profile(const uint8_t *path, size_t path_len, const uint8_t *request, size_t len, uint8_t *out, size_t capacity);
#ifdef __cplusplus
}
#endif
#endif
