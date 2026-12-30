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
/* Lifecycle diagnostics do not require a running handle. Fixed event catalogue,
 * at most 64 records; diagnostics output capacity must be 32768 bytes.
 * begin returns 0 on failure. No credentials or raw OS error text. */
enum pg_lifecycle_event {
    PG_START_REQUESTED = 1, PG_CREDENTIALS_FAILED = 2, PG_INPUT_INVALID = 3,
    PG_CORE_BUSY = 4, PG_CONFIG_LOADING = 5, PG_CONFIG_FAILED = 6,
    PG_TUN_REQUIRED = 7, PG_IPV6_REQUIRED = 8, PG_DNS_REQUIRED = 9,
    PG_DNS_SETTINGS_FAILED = 10, PG_RUNTIME_BUILDING = 11, PG_RUNTIME_FAILED = 12,
    PG_CORE_BUILDING = 13, PG_CORE_FAILED = 14, PG_CONFIG_CHANGED = 15,
    PG_PACKET_PORT_FAILED = 16, PG_LISTENERS_BINDING = 17, PG_LISTENER_BIND_FAILED = 18,
    PG_CORE_READY = 19, PG_VPN_CONFIGURING = 20, PG_VPN_SETTINGS_FAILED = 21,
    PG_VPN_PERMISSION_DENIED = 22, PG_VPN_READY = 23, PG_PACKET_INPUT_FAILED = 24,
    PG_PACKET_OUTPUT_FAILED = 25, PG_CORE_PACKET_FAILED = 26, PG_CORE_LISTENER_FAILED = 27,
    PG_STOP_REQUESTED = 28, PG_STOPPED = 29, PG_STOP_DRAINING = 30,
    PG_STOP_FAILED = 31, PG_VPN_RELEASE_FAILED = 32, PG_START_CANCELLED = 33,
    PG_START_PANIC = 34, PG_VPN_LAUNCH_FAILED = 35, PG_VPN_SETTINGS_READING = 36
};
uint64_t pg_lifecycle_begin(void);
intptr_t pg_lifecycle_record(uint64_t attempt, uint32_t event, int32_t os_code);
intptr_t pg_lifecycle_diagnostics(uint8_t *out, size_t capacity);
int64_t pg_start(uint64_t attempt, const uint8_t *path, size_t path_len, const uint8_t *credentials, size_t credentials_len);
intptr_t pg_stop(uint64_t handle);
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
