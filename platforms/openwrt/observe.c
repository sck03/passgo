/* Read-only OpenWrt observation. No proxy, routing, DNS or configuration writes. */
#define _GNU_SOURCE
#include <ctype.h>
#include <errno.h>
#include <inttypes.h>
#include <limits.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#include <fcntl.h>
#define JSMN_STATIC
#define JSMN_STRICT
#include "../../vendor/jsmn/jsmn.h"

#ifndef PG_STATE
#define PG_STATE "/var/run/passgo-owned"
#endif
#ifndef PG_PROC
#define PG_PROC "/proc"
#endif
#ifndef PG_CONTROL
#define PG_CONTROL "/var/run/passgo/control.sock"
#endif
#ifndef PG_PROGRAM
#define PG_PROGRAM "/usr/bin/passgo"
#endif
#ifndef PG_CONFIG
#define PG_CONFIG "/etc/passgo/client.toml"
#endif
#ifndef PG_CREDENTIALS
#define PG_CREDENTIALS "/etc/passgo/environment"
#endif
#ifndef PG_PROFILE_DIR
#define PG_PROFILE_DIR "/etc/passgo"
#endif
#ifndef PASSGO_BUILD_LABEL
#define PASSGO_BUILD_LABEL "development"
#endif
#define CONTROL_VERSION "4"
#define MESSAGE_LIMIT 65536
#define TOKEN_LIMIT 512

static bool number(const char *s, size_t length, uint64_t *value) {
    uint64_t out = 0;
    if (!length || length > 20) return false;
    for (size_t i = 0; i < length; ++i) {
        unsigned char c = (unsigned char)s[i];
        if (c < '0' || c > '9' || out > (UINT64_MAX - (c - '0')) / 10) return false;
        out = out * 10 + (c - '0');
    }
    *value = out;
    return true;
}
static ssize_t file_text(const char *path, char *out, size_t limit) {
    int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    struct stat st;
    if (fd < 0) return -1;
    if (fstat(fd, &st) || !S_ISREG(st.st_mode)) { close(fd); return -1; }
    size_t used = 0;
    while (used < limit) {
        ssize_t n = read(fd, out + used, limit - used);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) { close(fd); return -1; }
        if (!n) { out[used] = 0; close(fd); return (ssize_t)used; }
        used += (size_t)n;
    }
    char extra;
    ssize_t n;
    do { n = read(fd, &extra, 1); } while (n < 0 && errno == EINTR);
    close(fd);
    if (n != 0) return -1;
    out[used] = 0;
    return (ssize_t)used;
}
static void trim(char *text) {
    size_t n = strlen(text);
    while (n && isspace((unsigned char)text[n - 1])) text[--n] = 0;
}
static bool hex_id(const char *text) {
    if (strlen(text) != 32) return false;
    for (size_t i = 0; i < 32; ++i)
        if (!((text[i] >= '0' && text[i] <= '9') || (text[i] >= 'a' && text[i] <= 'f'))) return false;
    return true;
}
static int presence(const char *path) {
    struct stat st;
    if (!lstat(path, &st)) return S_ISREG(st.st_mode) ? 1 : -1;
    return errno == ENOENT ? 0 : -1;
}
static const char *boolean(int value) { return value < 0 ? "null" : value ? "true" : "false"; }
static bool child(uint64_t *pid, uint64_t *birth) {
    char text[129], *save = NULL;
    if (file_text(PG_STATE "/child", text, 128) < 0) return false;
    char *p = strtok_r(text, " \t\r\n", &save), *b = strtok_r(NULL, " \t\r\n", &save);
    return p && b && !strtok_r(NULL, " \t\r\n", &save) && number(p, strlen(p), pid) &&
        number(b, strlen(b), birth) && *pid > 0 && *pid <= INT_MAX;
}
static bool process_stat(uint64_t pid, uint64_t *ticks, uint64_t *birth) {
    char path[256], text[4097], *save = NULL;
    snprintf(path, sizeof(path), PG_PROC "/%" PRIu64 "/stat", pid);
    if (file_text(path, text, 4096) < 0) return false;
    char *tail = strrchr(text, ')');
    if (!tail) return false;
    uint64_t user = 0, system = 0;
    size_t index = 0;
    for (char *s = strtok_r(tail + 1, " \t\r\n", &save); s; s = strtok_r(NULL, " \t\r\n", &save), ++index) {
        if (index == 11 && !number(s, strlen(s), &user)) return false;
        if (index == 12 && !number(s, strlen(s), &system)) return false;
        if (index == 19) {
            if (!number(s, strlen(s), birth) || user > UINT64_MAX - system) return false;
            *ticks = user + system;
            return true;
        }
    }
    return false;
}
static bool stat_kib(const char *text, const char *key, uint64_t *bytes) {
    const size_t size = strlen(key);
    for (const char *p = text; *p; ) {
        const char *end = strchr(p, '\n');
        if (!end) end = p + strlen(p);
        if ((size_t)(end - p) > size && !strncmp(p, key, size)) {
            const char *n = p + size;
            while (n < end && isspace((unsigned char)*n)) ++n;
            const char *stop = n;
            while (stop < end && isdigit((unsigned char)*stop)) ++stop;
            uint64_t value;
            if (!number(n, (size_t)(stop - n), &value) || value > UINT64_MAX / 1024) return false;
            while (stop < end && isspace((unsigned char)*stop)) ++stop;
            if (end - stop != 2 || strncmp(stop, "kB", 2)) return false;
            *bytes = value * 1024;
            return true;
        }
        p = *end ? end + 1 : end;
    }
    return false;
}
static bool program_identity(uint64_t pid, uint64_t birth) {
    char path[256], executable[257]; uint64_t ticks, actual;
    snprintf(path, sizeof(path), PG_PROC "/%" PRIu64 "/exe", pid);
    ssize_t n = readlink(path, executable, 256);
    if (n < 0 || n >= 256) return false;
    executable[n] = 0;
    return !strcmp(executable, PG_PROGRAM) && process_stat(pid, &ticks, &actual) && actual == birth;
}
static int64_t milliseconds(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) return -1;
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}
static bool wait_socket(int fd, short events, int64_t deadline) {
    for (;;) {
        int64_t left = deadline - milliseconds();
        if (left <= 0 || left > 3000) return false;
        struct pollfd p = {fd, events, 0};
        int result = poll(&p, 1, (int)left);
        if (result < 0 && errno == EINTR) continue;
        return result > 0 && (p.revents & events);
    }
}
static ssize_t health(char *out, pid_t *peer, bool *missing) {
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) return -1;
    struct sockaddr_un address = {0};
    address.sun_family = AF_UNIX;
    if (strlen(PG_CONTROL) >= sizeof(address.sun_path)) { close(fd); return -1; }
    memcpy(address.sun_path, PG_CONTROL, strlen(PG_CONTROL) + 1);
    int64_t deadline = milliseconds() + 3000;
    if (connect(fd, (struct sockaddr *)&address, sizeof(address))) {
        *missing = errno == ENOENT;
        if (errno != EINPROGRESS || !wait_socket(fd, POLLOUT, deadline)) { close(fd); return -1; }
        int error = 0; socklen_t size = sizeof(error);
        if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &size) || error) { close(fd); return -1; }
    }
    struct ucred credentials; socklen_t size = sizeof(credentials);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &credentials, &size) || credentials.uid != geteuid()) { close(fd); return -1; }
    *peer = credentials.pid;
    static const char request[] = "{\"version\":" CONTROL_VERSION ",\"command\":{\"type\":\"health\"}}\n";
    size_t sent = 0;
    while (sent < sizeof(request) - 1) {
        if (!wait_socket(fd, POLLOUT, deadline)) { close(fd); return -1; }
        ssize_t n = send(fd, request + sent, sizeof(request) - 1 - sent, MSG_NOSIGNAL);
        if (n < 0 && (errno == EAGAIN || errno == EINTR)) continue;
        if (n <= 0) { close(fd); return -1; }
        sent += (size_t)n;
    }
    size_t used = 0;
    while (used < MESSAGE_LIMIT + 1) {
        if (!wait_socket(fd, POLLIN, deadline)) { close(fd); return -1; }
        ssize_t n = recv(fd, out + used, MESSAGE_LIMIT + 1 - used, 0);
        if (n < 0 && (errno == EAGAIN || errno == EINTR)) continue;
        if (n <= 0) { close(fd); return -1; }
        char *newline = memchr(out + used, '\n', (size_t)n);
        if (newline) {
            size_t length = (size_t)(newline - out);
            close(fd);
            if (length > MESSAGE_LIMIT) return -1;
            out[length] = 0;
            return (ssize_t)length;
        }
        used += (size_t)n;
    }
    close(fd); return -1;
}
static bool token_is(const char *json, const jsmntok_t *token, const char *text) {
    return token->start >= 0 && token->end >= token->start &&
        (size_t)(token->end - token->start) == strlen(text) && !strncmp(json + token->start, text, strlen(text));
}
static int field(const char *json, const jsmntok_t *tokens, int count, int root, const char *name) {
    if (root < 0 || tokens[root].type != JSMN_OBJECT) return -1;
    for (int i = root + 1; i + 1 < count && tokens[i].start < tokens[root].end; ) {
        if (tokens[i].type != JSMN_STRING) return -1;
        if (token_is(json, &tokens[i], name)) return i + 1;
        int end = tokens[i + 1].end; i += 2;
        while (i < count && tokens[i].start < end) ++i;
    }
    return -1;
}
static int core_token(const char *json, jsmntok_t *tokens, int count) {
    int version = field(json, tokens, count, 0, "version"), error = field(json, tokens, count, 0, "error");
    int core = field(json, tokens, count, 0, "health");
    if (version < 0 || tokens[version].type != JSMN_PRIMITIVE || !token_is(json, &tokens[version], CONTROL_VERSION) || error < 0 || tokens[error].type != JSMN_PRIMITIVE || !token_is(json, &tokens[error], "null") || core < 0 || tokens[core].type != JSMN_OBJECT) return -1;
    int instance = field(json, tokens, count, core, "instance"), generation = field(json, tokens, count, core, "generation");
    int running = field(json, tokens, count, core, "running");
    char id[33]; uint64_t number_value;
    if (instance < 0 || tokens[instance].type != JSMN_STRING || tokens[instance].end - tokens[instance].start != 32) return -1;
    memcpy(id, json + tokens[instance].start, 32); id[32] = 0;
    if (!hex_id(id) || generation < 0 || tokens[generation].type != JSMN_PRIMITIVE || !number(json + tokens[generation].start, (size_t)(tokens[generation].end - tokens[generation].start), &number_value) || !number_value) return -1;
    if (running < 0 || tokens[running].type != JSMN_PRIMITIVE || !(token_is(json, &tokens[running], "true") || token_is(json, &tokens[running], "false"))) return -1;
    return core;
}
static void process(uint64_t pid, uint64_t birth) {
    char path[256], text[65537], executable[257]; uint64_t ticks, actual_birth, rss;
    snprintf(path, sizeof(path), PG_PROC "/%" PRIu64 "/exe", pid);
    ssize_t n = readlink(path, executable, 256);
    if (n < 0 || n >= 256) goto unknown;
    executable[n] = 0;
    if (strcmp(executable, PG_PROGRAM) || !process_stat(pid, &ticks, &actual_birth) || actual_birth != birth) goto unknown;
    snprintf(path, sizeof(path), PG_PROC "/%" PRIu64 "/status", pid);
    if (file_text(path, text, 16384) < 0 || !stat_kib(text, "VmRSS:", &rss)) goto unknown;
    if (file_text(PG_PROC "/stat", text, 65536) < 0 || strncmp(text, "cpu ", 4)) goto unknown;
    char *save = NULL, *line = strtok_r(text, "\n", &save), *words = NULL;
    uint64_t total = 0; unsigned int cores = 0, values = 0;
    for (char *word = strtok_r(line + 4, " \t", &words); word && values < 8; word = strtok_r(NULL, " \t", &words), ++values) {
        uint64_t value;
        if (!number(word, strlen(word), &value) || value > UINT64_MAX - total) goto unknown;
        total += value;
    }
    if (values != 8) goto unknown;
    while ((line = strtok_r(NULL, "\n", &save))) if (!strncmp(line, "cpu", 3) && isdigit((unsigned char)line[3])) ++cores;
    if (!cores || cores > 4096) goto unknown;
    uint64_t pss = 0, anonymous = 0; bool has_pss = false, has_anonymous = false;
    snprintf(path, sizeof(path), PG_PROC "/%" PRIu64 "/smaps_rollup", pid);
    if (file_text(path, text, 65536) >= 0) { has_pss = stat_kib(text, "Pss:", &pss); has_anonymous = stat_kib(text, "Anonymous:", &anonymous); }
    uint64_t after_pid, after_birth;
    uint64_t guard_ticks;
    if (!process_stat(pid, &guard_ticks, &actual_birth) || actual_birth != birth || !child(&after_pid, &after_birth) || after_pid != pid || after_birth != birth) goto unknown;
    printf("{\"identity\":\"%" PRIu64 ":%" PRIu64 "\",\"rss_bytes\":%" PRIu64 ",\"cpu_ticks\":%" PRIu64 ",\"system_ticks\":%" PRIu64 ",\"cpu_count\":%u,\"pss_bytes\":", pid, birth, rss, ticks, total, cores);
    if (has_pss) printf("%" PRIu64, pss); else printf("null");
    printf(",\"anonymous_bytes\":"); if (has_anonymous) printf("%" PRIu64, anonymous); else printf("null");
    printf("}"); return;
unknown: printf("null");
}
static const char *confirmation(const char *phase, int confirmed, uint64_t *pending, bool *known) {
    *pending = 0; *known = false;
    if (!strcmp(phase, "uninitialized") || !strcmp(phase, "stopped") || !strcmp(phase, "blocked")) { *known = true; return "none"; }
    if (strcmp(phase, "active")) return "unknown";
    if (confirmed == 1) { *known = true; return "confirmed"; }
    if (confirmed < 0) return "unknown";
    char text[129], boot[129], uptime[129], *save = NULL;
    if (file_text(PG_STATE "/deadline", text, 128) < 0 || file_text(PG_PROC "/sys/kernel/random/boot_id", boot, 128) < 0 || file_text(PG_PROC "/uptime", uptime, 128) < 0) return "pending_unknown";
    trim(boot); char *id = strtok_r(text, " \t\r\n", &save), *end = strtok_r(NULL, " \t\r\n", &save);
    uint64_t deadline, now; size_t digits = strspn(uptime, "0123456789");
    if (!id || !end || strtok_r(NULL, " \t\r\n", &save) || strcmp(id, boot) || strlen(end) > 10 || !number(end, strlen(end), &deadline) || !number(uptime, digits, &now)) return "pending_unknown";
    *pending = deadline > now ? deadline - now : 0;
    if (*pending > 90) return "pending_unknown";
    *known = true; return *pending ? "pending" : "expired";
}
int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--version")) { puts("passgo-observe " PASSGO_BUILD_LABEL); return 0; }
    if (argc != 1) return 64;
    char before[34] = "", after[34] = "", phase[33] = "unknown";
    if (file_text(PG_STATE "/activation", before, 33) >= 0) trim(before);
    uint64_t pid = 0, birth = 0; bool owned = child(&pid, &birth);
    char json[MESSAGE_LIMIT + 2]; jsmntok_t tokens[TOKEN_LIMIT]; pid_t peer = 0;
    bool missing = false;
    ssize_t length = health(json, &peer, &missing); int core = -1;
    if (length >= 0 && owned && (uint64_t)peer == pid) {
        jsmn_parser parser; jsmn_init(&parser);
        int count = jsmn_parse(&parser, json, (size_t)length, tokens, TOKEN_LIMIT);
        if (count > 0 && tokens[0].type == JSMN_OBJECT && tokens[0].end == length) core = core_token(json, tokens, count);
    }
    if (file_text(PG_STATE "/phase", phase, 32) >= 0) trim(phase);
    if (strcmp(phase, "active") && strcmp(phase, "starting") && strcmp(phase, "stopped") && strcmp(phase, "blocked")) strcpy(phase, "unknown");
    int activating = presence(PG_PROFILE_DIR "/activation.pending");
    int restoring = presence(PG_PROFILE_DIR "/restore.pending");
    int preparing = presence(PG_STATE "/preparing");
    bool fail_closed = !strcmp(phase, "blocked");
    char preparation[17] = {0};
    if (preparing == 1 && file_text(PG_STATE "/preparing", preparation, 16) >= 0) trim(preparation);
    if (restoring == 1) {
        strcpy(phase, "recovering");
    } else if (restoring < 0 || preparing < 0 || activating < 0) {
        strcpy(phase, "unknown");
    } else if (preparing && strcmp(phase, "starting")) {
        strcpy(phase, "preparing");
    } else if (activating && strcmp(phase, "active") && strcmp(phase, "starting")) {
        strcpy(phase, "recovering");
    } else if (missing && !owned && !activating && !preparing &&
               presence(PG_CONTROL) == 0 && presence(PG_STATE "/phase") == 0 &&
               presence(PG_STATE "/owner") == 0 && presence(PG_STATE "/child") == 0 &&
               presence(PG_STATE "/activation") == 0 && presence(PG_STATE "/confirmed") == 0) {
        strcpy(phase, "uninitialized");
    }
    if (file_text(PG_STATE "/activation", after, 33) >= 0) trim(after);
    bool same_activation = hex_id(before) && !strcmp(before, after) && !strcmp(phase, "active");
    if (hex_id(before) && hex_id(after) && strcmp(before, after)) core = -1;
    uint64_t final_pid, final_birth;
    if (!child(&final_pid, &final_birth) || final_pid != pid || final_birth != birth || !program_identity(pid, birth)) core = -1;
    uint64_t pending; bool pending_known;
    const char *confirmed = confirmation(phase, presence(PG_STATE "/confirmed"), &pending, &pending_known);
    printf("{\"observer_version\":1,\"core\":");
    if (core >= 0) fwrite(json + tokens[core].start, 1, (size_t)(tokens[core].end - tokens[core].start), stdout); else printf("null");
    printf(",\"gateway\":{\"version\":\"" PASSGO_BUILD_LABEL "\",\"phase\":\"%s\",\"activation\":", phase);
    if (same_activation) printf("\"%s\"", before); else printf("null");
    printf(",\"confirmation\":\"%s\",\"pending\":", confirmed);
    if (pending_known) printf("%" PRIu64, pending); else printf("null");
    printf(",\"interface_waiting\":%s,\"failure_blocked\":%s",
           boolean(!strcmp(phase, "preparing") && !strcmp(preparation, "ingress")), boolean(fail_closed));
    printf(",\"configured\":%s,\"credentials\":%s},\"process\":", boolean(presence(PG_CONFIG)), boolean(presence(PG_CREDENTIALS)));
    if (core >= 0) process(pid, birth); else printf("null");
    puts("}"); return 0;
}
