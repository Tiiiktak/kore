/*
 * kore_pty_shim.c — Minimalist, crash-isolated per-session PTY holder for Kore.
 *
 * Pure C99 + POSIX/Linux (epoll, openpty, Unix domain socket, 0 third-party deps).
 * Footprint: <50 KiB binary, ~1-5 MiB RSS depending on ring size.
 *
 * Responsibilities (intentionally frozen & ultra-minimal):
 *   1. Spawn child in its own session (setsid + TIOCSCTTY) behind a real kernel PTY.
 *   2. Continuously drain master_fd into a bounded ring buffer with monotonic 64-bit
 *      byte_seq, EVEN WHILE PtyDaemon IS DISCONNECTED OR KILLED (-9).
 *   3. Serve framed binary IPC over a 0600 Unix domain socket:
 *      - ATTACH(since_byte_seq): replaces stale daemon connection, replays exact delta.
 *      - GET_META: non-disruptive probe returning live child_pid/pgid/fg_pgid/mode_bits/seqs.
 *      - INPUT / RESIZE / SIGNAL / DETACH / KILL_AND_EXIT / ACK_EXIT.
 *   4. Retain exit code + trailing ring after child exit until ACK_EXIT or retention timeout.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#ifdef __APPLE__
#include <poll.h>
#include <util.h>
#else
#include <pty.h>
#include <sys/epoll.h>
#endif
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#ifdef __APPLE__
#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif
#ifndef SOCK_NONBLOCK
#define SOCK_NONBLOCK 0
#endif
#ifndef SOCK_CLOEXEC
#define SOCK_CLOEXEC 0
#endif
#define EPOLLIN     0x001
#define EPOLLOUT    0x004
#define EPOLLERR    0x008
#define EPOLLHUP    0x010
#define EPOLLRDHUP  0x2000
#define EPOLL_CTL_ADD 1
#define EPOLL_CTL_DEL 2
#define EPOLL_CTL_MOD 3
#define EPOLL_CLOEXEC 0

typedef union epoll_data {
    void *ptr;
    int fd;
} epoll_data_t;

struct epoll_event {
    uint32_t events;
    epoll_data_t data;
};

#define KORE_POLL_MAX 64
typedef struct {
    int fd;
    uint32_t events;
    void *ptr;
} KorePollSlot;

static KorePollSlot g_poll_slots[KORE_POLL_MAX];
static int g_poll_count = 0;

static int epoll_create1(int flags) {
    (void)flags;
    g_poll_count = 0;
    return 0;
}

static int epoll_ctl(int epfd, int op, int fd, struct epoll_event *ev) {
    (void)epfd;
    int idx = -1;
    for (int i = 0; i < g_poll_count; i++) {
        if (g_poll_slots[i].fd == fd) { idx = i; break; }
    }
    if (op == EPOLL_CTL_DEL) {
        if (idx < 0) { errno = ENOENT; return -1; }
        g_poll_slots[idx] = g_poll_slots[g_poll_count - 1];
        g_poll_count--;
        return 0;
    }
    if (op == EPOLL_CTL_MOD) {
        if (idx < 0) { errno = ENOENT; return -1; }
        g_poll_slots[idx].events = ev->events;
        g_poll_slots[idx].ptr = ev->data.ptr;
        return 0;
    }
    if (op == EPOLL_CTL_ADD) {
        if (idx >= 0) {
            g_poll_slots[idx].events = ev->events;
            g_poll_slots[idx].ptr = ev->data.ptr;
            return 0;
        }
        if (g_poll_count >= KORE_POLL_MAX) { errno = ENOMEM; return -1; }
        g_poll_slots[g_poll_count].fd = fd;
        g_poll_slots[g_poll_count].events = ev->events;
        g_poll_slots[g_poll_count].ptr = ev->data.ptr;
        g_poll_count++;
        return 0;
    }
    errno = EINVAL;
    return -1;
}

static int epoll_wait(int epfd, struct epoll_event *out, int maxevents, int timeout_ms) {
    (void)epfd;
    struct pollfd pfds[KORE_POLL_MAX];
    int n = g_poll_count;
    for (int i = 0; i < n; i++) {
        pfds[i].fd = g_poll_slots[i].fd;
        short ev = 0;
        if (g_poll_slots[i].events & (EPOLLIN | EPOLLRDHUP)) ev |= POLLIN;
        if (g_poll_slots[i].events & EPOLLOUT) ev |= POLLOUT;
        pfds[i].events = ev;
        pfds[i].revents = 0;
    }
    int rc = poll(pfds, (nfds_t)n, timeout_ms);
    if (rc <= 0) return rc;
    int produced = 0;
    for (int i = 0; i < n && produced < maxevents; i++) {
        if (pfds[i].revents == 0) continue;
        uint32_t rev = 0;
        if (pfds[i].revents & POLLIN) rev |= EPOLLIN;
        if (pfds[i].revents & POLLOUT) rev |= EPOLLOUT;
        if (pfds[i].revents & POLLHUP) rev |= EPOLLHUP;
        if (pfds[i].revents & (POLLERR | POLLNVAL)) rev |= EPOLLERR;
        out[produced].events = rev;
        out[produced].data.ptr = g_poll_slots[i].ptr;
        produced++;
    }
    return produced;
}

static int kore_set_fd_flags(int fd, bool nonblock, bool cloexec) {
    if (cloexec) {
        int f = fcntl(fd, F_GETFD, 0);
        if (f >= 0) fcntl(fd, F_SETFD, f | FD_CLOEXEC);
    }
    if (nonblock) {
        int fl = fcntl(fd, F_GETFL, 0);
        if (fl >= 0) fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    }
    return fd;
}

static int kore_pipe2(int fds[2], int flags) {
    if (pipe(fds) != 0) return -1;
    bool nb = (flags & O_NONBLOCK) != 0;
    bool ce = (flags & O_CLOEXEC) != 0;
    kore_set_fd_flags(fds[0], nb, ce);
    kore_set_fd_flags(fds[1], nb, ce);
    return 0;
}
#define pipe2 kore_pipe2

static int kore_accept4(int fd, struct sockaddr *addr, socklen_t *len, int flags) {
    (void)flags;
    int cfd = accept(fd, addr, len);
    if (cfd >= 0) kore_set_fd_flags(cfd, true, true);
    return cfd;
}
#define accept4 kore_accept4
#endif

/* Frame types */
#define C2S_ATTACH        0x01
#define C2S_INPUT         0x02
#define C2S_RESIZE        0x03
#define C2S_SIGNAL        0x04
#define C2S_GET_META      0x05
#define C2S_DETACH        0x06
#define C2S_KILL_AND_EXIT 0x07
#define C2S_ACK_EXIT      0x08
#define C2S_SET_META      0x09

#define S2C_ATTACH_ACK    0x81
#define S2C_DATA          0x82
#define S2C_REPLAY_DONE   0x83
#define S2C_EXITED        0x84
#define S2C_META          0x85
#define S2C_ERROR         0x86

#define FRAME_HDR_LEN      8
#define META_BIN_LEN       40
#define MAX_FRAME_PAYLOAD  (4 * 1024 * 1024)
#define MAX_CLIENT_OUTBUF  (8 * 1024 * 1024)
#define MAX_PTY_OUTBUF     (4 * 1024 * 1024)
#define PTY_OUT_HIGH_WATER (1 * 1024 * 1024)
#define MAX_CLIENTS        16
#define REPLAY_CHUNK_SIZE  65536
#define REPLAY_LOW_WATER   (2 * 1024 * 1024)
#define EXIT_RETAIN_MS     120000

/* Mode bits (matching Kore binary_wire.py: bit 5 = CANONICAL_ECHO) */
#define MODE_CANONICAL_ECHO 0x20

static int g_sig_pipe[2] = {-1, -1};

static void sigchld_handler(int sig) {
    (void)sig;
    int saved = errno;
    uint8_t b = 1;
    ssize_t r = write(g_sig_pipe[1], &b, 1);
    (void)r;
    errno = saved;
}

static uint64_t monotonic_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000ULL);
}

/* Little-endian pack/unpack helpers */
static void put_u16_le(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)(v & 0xFF);
    p[1] = (uint8_t)((v >> 8) & 0xFF);
}
static void put_u32_le(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)(v & 0xFF);
    p[1] = (uint8_t)((v >> 8) & 0xFF);
    p[2] = (uint8_t)((v >> 16) & 0xFF);
    p[3] = (uint8_t)((v >> 24) & 0xFF);
}
static void put_i32_le(uint8_t *p, int32_t v) {
    put_u32_le(p, (uint32_t)v);
}
static void put_u64_le(uint8_t *p, uint64_t v) {
    for (int i = 0; i < 8; i++) p[i] = (uint8_t)((v >> (8 * i)) & 0xFF);
}
static uint16_t get_u16_le(const uint8_t *p) {
    return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}
static uint32_t get_u32_le(const uint8_t *p) {
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}
static int32_t get_i32_le(const uint8_t *p) {
    return (int32_t)get_u32_le(p);
}
static uint64_t get_u64_le(const uint8_t *p) {
    uint64_t v = 0;
    for (int i = 0; i < 8; i++) v |= ((uint64_t)p[i] << (8 * i));
    return v;
}

/* Dynamic byte buffer */
typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
    size_t head;
} ByteBuf;

static void buf_free(ByteBuf *b) {
    free(b->data);
    b->data = NULL;
    b->len = b->cap = b->head = 0;
}

static size_t buf_avail(const ByteBuf *b) {
    return b->len - b->head;
}

static bool buf_append(ByteBuf *b, const void *src, size_t n, size_t max_bytes) {
    if (n == 0) return true;
    size_t avail = buf_avail(b);
    if (avail + n > max_bytes) return false;
    if (b->head > 0 && (b->len + n > b->cap)) {
        if (avail > 0) memmove(b->data, b->data + b->head, avail);
        b->len = avail;
        b->head = 0;
    }
    if (b->len + n > b->cap) {
        size_t new_cap = b->cap ? b->cap * 2 : 8192;
        while (new_cap < b->len + n) new_cap *= 2;
        if (new_cap > max_bytes + 4096) new_cap = b->len + n;
        uint8_t *nd = (uint8_t *)realloc(b->data, new_cap);
        if (!nd) return false;
        b->data = nd;
        b->cap = new_cap;
    }
    memcpy(b->data + b->len, src, n);
    b->len += n;
    return true;
}

static void buf_consume(ByteBuf *b, size_t n) {
    b->head += n;
    if (b->head >= b->len) {
        b->head = b->len = 0;
    } else if (b->head >= 65536 && b->head * 2 >= b->len) {
        size_t rem = b->len - b->head;
        memmove(b->data, b->data + b->head, rem);
        b->head = 0;
        b->len = rem;
    }
}

/* Read /proc/<pid>/stat field 22 (starttime in clock ticks) */
static uint64_t read_pid_start_ticks(pid_t pid) {
    if (pid <= 1) return 0;
    char path[64];
    snprintf(path, sizeof(path), "/proc/%d/stat", (int)pid);
    FILE *fp = fopen(path, "r");
    if (!fp) return 0;
    char buf[2048];
    size_t n = fread(buf, 1, sizeof(buf) - 1, fp);
    fclose(fp);
    buf[n] = '\0';
    char *rp = strrchr(buf, ')');
    if (!rp) return 0;
    /* Fields after ') ': 3=state ... 22=starttime => 19th token after ')' (0-indexed: 19) */
    char *p = rp + 1;
    int field = 3;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        if (field == 22) {
            return strtoull(p, NULL, 10);
        }
        while (*p && *p != ' ') p++;
        field++;
    }
    return 0;
}

typedef struct Client {
    int fd;
    bool attached;
    bool peer_eof;
    bool close_after_flush;
    bool replaying;
    uint64_t replay_cur_seq;
    uint64_t replay_end_seq;
    bool replay_send_exited;
    ByteBuf in_buf;
    ByteBuf out_buf;
} Client;

typedef struct {
    int ep_fd;
    int listen_fd;
    int master_fd;
    pid_t child_pid;
    uint64_t child_start_ticks;
    bool child_alive;
    int32_t exit_code;
    uint64_t exited_at_ms;
    bool killing;
    uint64_t kill_deadline_ms;
    bool should_exit;

    uint16_t cols;
    uint16_t rows;
    uint16_t px_w;
    uint16_t px_h;

    char sock_path[128];
    dev_t bound_dev;
    ino_t bound_ino;
    bool has_bound_inode;
    char meta_json[4096];

    uint8_t *ring;
    size_t ring_cap;
    uint64_t base_seq;
    uint64_t head_seq;

    ByteBuf pty_out;

    Client clients[MAX_CLIENTS];
    Client *attached_client;
} ShimState;

static void unlink_owned_socket(const ShimState *st) {
    if (!st->has_bound_inode || !st->sock_path[0]) return;
    struct stat cur;
    if (lstat(st->sock_path, &cur) == 0 &&
        cur.st_dev == st->bound_dev &&
        cur.st_ino == st->bound_ino) {
        unlink(st->sock_path);
    }
}

static size_t json_escape_str(const char *src, char *dst, size_t dst_cap) {
    if (dst_cap == 0) return 0;
    size_t out = 0;
    for (const unsigned char *p = (const unsigned char *)src; *p; p++) {
        unsigned char c = *p;
        if (c == '"' || c == '\\') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = (char)c;
        } else if (c == '\b') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = 'b';
        } else if (c == '\f') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = 'f';
        } else if (c == '\n') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = 'n';
        } else if (c == '\r') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = 'r';
        } else if (c == '\t') {
            if (out + 2 >= dst_cap) break;
            dst[out++] = '\\';
            dst[out++] = 't';
        } else if (c < 0x20) {
            if (out + 6 >= dst_cap) break;
            snprintf(dst + out, dst_cap - out, "\\u%04x", (unsigned int)c);
            out += 6;
        } else {
            if (out + 1 >= dst_cap) break;
            dst[out++] = (char)c;
        }
    }
    dst[out] = '\0';
    return out;
}

static void epoll_mod_fd(int ep_fd, int fd, uint32_t events, void *ptr) {
    struct epoll_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.events = events;
    ev.data.ptr = ptr;
    if (epoll_ctl(ep_fd, EPOLL_CTL_MOD, fd, &ev) < 0 && errno == ENOENT) {
        epoll_ctl(ep_fd, EPOLL_CTL_ADD, fd, &ev);
    }
}

static bool pty_input_paused(const ShimState *st) {
    return st->master_fd >= 0 && buf_avail(&st->pty_out) >= PTY_OUT_HIGH_WATER;
}

static void update_client_events(ShimState *st, Client *c) {
    if (c->fd < 0) return;
    uint32_t ev = 0;
    /* Once peer_eof is set, NEVER re-arm EPOLLIN or level-triggered EPOLLRDHUP
     * (keeping EPOLLRDHUP armed after peer SHUT_WR would busy-spin epoll_wait). */
    if (!c->peer_eof) {
        ev |= EPOLLRDHUP;
        /* Apply backpressure to attached clients while pty_out is above high-water;
         * non-attached control/probe connections (GET_META, KILL_AND_EXIT, RESIZE) stay readable. */
        if (!(c->attached && pty_input_paused(st))) {
            ev |= EPOLLIN;
        }
    }
    if (buf_avail(&c->out_buf) > 0 || c->replaying) ev |= EPOLLOUT;
    if (ev == 0) {
        epoll_ctl(st->ep_fd, EPOLL_CTL_DEL, c->fd, NULL);
    } else {
        epoll_mod_fd(st->ep_fd, c->fd, ev, c);
    }
}

static void update_all_client_events(ShimState *st) {
    for (int i = 0; i < MAX_CLIENTS; i++) {
        if (st->clients[i].fd >= 0) {
            update_client_events(st, &st->clients[i]);
        }
    }
}

static void update_pty_events(ShimState *st) {
    if (st->master_fd < 0) return;
    uint32_t ev = EPOLLIN;
    if (buf_avail(&st->pty_out) > 0) ev |= EPOLLOUT;
    epoll_mod_fd(st->ep_fd, st->master_fd, ev, &st->master_fd);
}

static void close_client(ShimState *st, Client *c) {
    if (c->fd < 0) return;
    epoll_ctl(st->ep_fd, EPOLL_CTL_DEL, c->fd, NULL);
    close(c->fd);
    c->fd = -1;
    if (st->attached_client == c) {
        st->attached_client = NULL;
    }
    c->attached = false;
    c->peer_eof = false;
    c->close_after_flush = false;
    c->replaying = false;
    c->replay_cur_seq = 0;
    c->replay_end_seq = 0;
    c->replay_send_exited = false;
    buf_free(&c->in_buf);
    buf_free(&c->out_buf);
}

static bool send_frame(ShimState *st, Client *c, uint8_t ftype, uint8_t flags,
                       const void *payload, uint32_t plen) {
    if (!c || c->fd < 0) return false;
    uint8_t hdr[FRAME_HDR_LEN];
    hdr[0] = ftype;
    hdr[1] = flags;
    hdr[2] = 0;
    hdr[3] = 0;
    put_u32_le(hdr + 4, plen);
    if (!buf_append(&c->out_buf, hdr, FRAME_HDR_LEN, MAX_CLIENT_OUTBUF)) {
        close_client(st, c);
        return false;
    }
    if (plen > 0 && payload != NULL) {
        if (!buf_append(&c->out_buf, payload, plen, MAX_CLIENT_OUTBUF)) {
            close_client(st, c);
            return false;
        }
    }
    update_client_events(st, c);
    return true;
}

static uint8_t probe_mode_bits(const ShimState *st) {
    if (st->master_fd < 0) return 0;
    struct termios tio;
    if (tcgetattr(st->master_fd, &tio) != 0) return 0;
    if ((tio.c_lflag & ICANON) && (tio.c_lflag & ECHO)) {
        return MODE_CANONICAL_ECHO;
    }
    return 0;
}

static uint32_t probe_fg_pgid(const ShimState *st) {
    if (st->master_fd < 0) return (uint32_t)(st->child_pid > 0 ? st->child_pid : 0);
    pid_t fg = tcgetpgrp(st->master_fd);
    if (fg > 0) return (uint32_t)fg;
    return (uint32_t)(st->child_pid > 0 ? st->child_pid : 0);
}

static void pack_meta_bin(const ShimState *st, uint8_t out[META_BIN_LEN], uint8_t gap) {
    memset(out, 0, META_BIN_LEN);
    put_u64_le(out + 0, st->base_seq);
    put_u64_le(out + 8, st->head_seq);
    put_u32_le(out + 16, (uint32_t)(st->child_pid > 0 ? st->child_pid : 0));
    put_u32_le(out + 20, (uint32_t)(st->child_pid > 0 ? st->child_pid : 0));
    put_u32_le(out + 24, probe_fg_pgid(st));
    put_u16_le(out + 28, st->cols);
    put_u16_le(out + 30, st->rows);
    out[32] = probe_mode_bits(st);
    out[33] = st->child_alive ? 1 : 0;
    put_i32_le(out + 34, st->exit_code);
    out[38] = gap;
    out[39] = 0;
}

static void ring_append(ShimState *st, const uint8_t *data, size_t n) {
    if (n == 0 || st->ring_cap == 0) return;
    if (n >= st->ring_cap) {
        /* Keep only the trailing ring_cap bytes */
        const uint8_t *tail = data + (n - st->ring_cap);
        uint64_t new_head = st->head_seq + (uint64_t)n;
        uint64_t new_base = new_head - (uint64_t)st->ring_cap;
        size_t pos = (size_t)(new_base % st->ring_cap);
        size_t first = st->ring_cap - pos;
        memcpy(st->ring + pos, tail, first);
        if (first < st->ring_cap) {
            memcpy(st->ring, tail + first, st->ring_cap - first);
        }
        st->base_seq = new_base;
        st->head_seq = new_head;
        return;
    }
    size_t pos = (size_t)(st->head_seq % st->ring_cap);
    size_t first = st->ring_cap - pos;
    if (n <= first) {
        memcpy(st->ring + pos, data, n);
    } else {
        memcpy(st->ring + pos, data, first);
        memcpy(st->ring, data + first, n - first);
    }
    st->head_seq += (uint64_t)n;
    if (st->head_seq - st->base_seq > (uint64_t)st->ring_cap) {
        st->base_seq = st->head_seq - (uint64_t)st->ring_cap;
    }
}

static bool send_data_frame(ShimState *st, Client *c, uint64_t end_seq,
                            const uint8_t *data, size_t n) {
    if (!c || c->fd < 0 || n == 0) return true;
    uint8_t hdr[FRAME_HDR_LEN + 8];
    hdr[0] = S2C_DATA;
    hdr[1] = 0;
    hdr[2] = 0;
    hdr[3] = 0;
    put_u32_le(hdr + 4, (uint32_t)(8 + n));
    put_u64_le(hdr + 8, end_seq);
    if (!buf_append(&c->out_buf, hdr, sizeof(hdr), MAX_CLIENT_OUTBUF)) {
        close_client(st, c);
        return false;
    }
    if (!buf_append(&c->out_buf, data, n, MAX_CLIENT_OUTBUF)) {
        close_client(st, c);
        return false;
    }
    update_client_events(st, c);
    return true;
}

static void send_exited_frame(ShimState *st, Client *c) {
    uint8_t pl[12];
    put_i32_le(pl, st->exit_code);
    put_u64_le(pl + 4, st->head_seq);
    send_frame(st, c, S2C_EXITED, 0, pl, sizeof(pl));
}

static void pump_client_replay(ShimState *st, Client *c) {
    uint8_t tmp[REPLAY_CHUNK_SIZE];
    while (c != NULL && c->fd >= 0 && c->replaying &&
           buf_avail(&c->out_buf) < REPLAY_LOW_WATER) {
        if (c->replay_cur_seq < st->base_seq) {
            c->replay_cur_seq = st->base_seq;
        }
        c->replay_end_seq = st->head_seq;
        if (c->replay_cur_seq < st->head_seq) {
            uint64_t rem = st->head_seq - c->replay_cur_seq;
            size_t take = (rem > REPLAY_CHUNK_SIZE) ? REPLAY_CHUNK_SIZE : (size_t)rem;
            size_t pos = (size_t)(c->replay_cur_seq % st->ring_cap);
            size_t first = st->ring_cap - pos;
            if (take <= first) {
                memcpy(tmp, st->ring + pos, take);
            } else {
                memcpy(tmp, st->ring + pos, first);
                memcpy(tmp + first, st->ring, take - first);
            }
            c->replay_cur_seq += (uint64_t)take;
            if (!send_data_frame(st, c, c->replay_cur_seq, tmp, take)) return;
        } else {
            uint8_t done_pl[8];
            put_u64_le(done_pl, st->head_seq);
            if (!send_frame(st, c, S2C_REPLAY_DONE, 0, done_pl, sizeof(done_pl))) return;
            c->replaying = false;
            if (!st->child_alive || c->replay_send_exited) {
                c->replay_send_exited = false;
                send_exited_frame(st, c);
            }
            break;
        }
    }
}

static void drain_client_before_close(ShimState *st, Client *c);

static void handle_attach(ShimState *st, Client *c, uint64_t since_seq) {
    /* Drain & flush any buffered/unread input from the replaced client before closing it
     * so a daemon restart/re-attach while paused never loses already-sent input bytes. */
    if (st->attached_client != NULL && st->attached_client != c) {
        Client *old = st->attached_client;
        drain_client_before_close(st, old);
        if (old->fd >= 0) {
            close_client(st, old);
        }
    }
    st->attached_client = c;
    c->attached = true;

    uint8_t gap = 0;
    uint64_t replay_from = since_seq;
    if (since_seq < st->base_seq || since_seq > st->head_seq) {
        gap = 1;
        replay_from = st->base_seq;
    }

    uint8_t ack[META_BIN_LEN];
    pack_meta_bin(st, ack, gap);
    if (!send_frame(st, c, S2C_ATTACH_ACK, 0, ack, sizeof(ack))) return;

    /* Start incremental EPOLLOUT-driven streaming replay */
    c->replaying = true;
    c->replay_cur_seq = replay_from;
    c->replay_end_seq = st->head_seq;
    c->replay_send_exited = !st->child_alive;
    pump_client_replay(st, c);
}

static void handle_get_meta(ShimState *st, Client *c) {
    uint8_t buf[META_BIN_LEN + 4608];
    pack_meta_bin(st, buf, 0);
    const char *meta_str = st->meta_json[0] ? st->meta_json : "{}";
    int jlen = snprintf(
        (char *)(buf + META_BIN_LEN),
        sizeof(buf) - META_BIN_LEN,
        "{\"shim_pid\":%d,\"child_pid\":%d,\"child_start_ticks\":%" PRIu64 ",\"meta\":%s}",
        (int)getpid(),
        (int)st->child_pid,
        st->child_start_ticks,
        meta_str
    );
    if (jlen < 0 || (size_t)jlen >= sizeof(buf) - META_BIN_LEN) {
        jlen = snprintf(
            (char *)(buf + META_BIN_LEN),
            sizeof(buf) - META_BIN_LEN,
            "{\"shim_pid\":%d,\"child_pid\":%d,\"child_start_ticks\":%" PRIu64 ",\"meta\":{}}",
            (int)getpid(),
            (int)st->child_pid,
            st->child_start_ticks
        );
        if (jlen < 0) jlen = 0;
    }
    send_frame(st, c, S2C_META, 0, buf, (uint32_t)(META_BIN_LEN + jlen));
}

static void apply_resize(ShimState *st, uint16_t cols, uint16_t rows, uint16_t px_w, uint16_t px_h) {
    if (cols < 2) cols = 2;
    if (rows < 1) rows = 1;
    st->cols = cols;
    st->rows = rows;
    st->px_w = px_w;
    st->px_h = px_h;
    if (st->master_fd < 0) return;
    struct winsize ws;
    memset(&ws, 0, sizeof(ws));
    ws.ws_col = cols;
    ws.ws_row = rows;
    ws.ws_xpixel = px_w;
    ws.ws_ypixel = px_h;
    ioctl(st->master_fd, TIOCSWINSZ, &ws);
    if (st->child_alive) {
        pid_t fg = tcgetpgrp(st->master_fd);
        if (fg > 1) kill(-fg, SIGWINCH);
        if (st->child_pid > 1 && fg != st->child_pid) kill(-st->child_pid, SIGWINCH);
    }
}

static void send_signal_to_child(ShimState *st, int sig, bool to_pgid) {
    if (!st->child_alive || st->child_pid <= 1) return;
    if (to_pgid) {
        if (st->master_fd >= 0) {
            pid_t fg = tcgetpgrp(st->master_fd);
            if (fg > 1 && fg != st->child_pid) kill(-fg, sig);
        }
        kill(-st->child_pid, sig);
    } else {
        kill(st->child_pid, sig);
    }
}

static void start_kill_and_exit(ShimState *st, uint32_t grace_ms) {
    if (grace_ms > 5000) grace_ms = 5000;
    if (!st->child_alive) {
        st->should_exit = true;
        return;
    }
    st->killing = true;
    st->kill_deadline_ms = monotonic_ms() + (uint64_t)(grace_ms > 0 ? grace_ms : 350);
    send_signal_to_child(st, SIGHUP, true);
    send_signal_to_child(st, SIGTERM, true);
}

static void dispatch_client_frame(ShimState *st, Client *c, uint8_t ftype,
                                  const uint8_t *pl, uint32_t plen) {
    switch (ftype) {
    case C2S_ATTACH: {
        uint64_t since = (plen >= 8) ? get_u64_le(pl) : 0;
        handle_attach(st, c, since);
        break;
    }
    case C2S_INPUT: {
        if (st->master_fd >= 0 && plen > 0) {
            if (!buf_append(&st->pty_out, pl, plen, MAX_PTY_OUTBUF)) {
                const char *msg = "pty input buffer overflow";
                fprintf(stderr, "kore-pty-shim: %s (have=%zu add=%u max=%u); closing client\n",
                        msg, buf_avail(&st->pty_out), plen, (unsigned)MAX_PTY_OUTBUF);
                buf_free(&c->in_buf);
                c->peer_eof = true;
                c->close_after_flush = true;
                send_frame(st, c, S2C_ERROR, 0, msg, (uint32_t)strlen(msg));
                return;
            }
            update_pty_events(st);
            update_all_client_events(st);
        }
        break;
    }
    case C2S_RESIZE: {
        if (plen >= 8) {
            apply_resize(st, get_u16_le(pl), get_u16_le(pl + 2),
                         get_u16_le(pl + 4), get_u16_le(pl + 6));
        }
        break;
    }
    case C2S_SIGNAL: {
        if (plen >= 5) {
            int32_t sig = get_i32_le(pl);
            bool pg = (pl[4] != 0);
            if (sig > 0 && sig < 64) send_signal_to_child(st, (int)sig, pg);
        }
        break;
    }
    case C2S_GET_META: {
        handle_get_meta(st, c);
        break;
    }
    case C2S_DETACH: {
        close_client(st, c);
        break;
    }
    case C2S_KILL_AND_EXIT: {
        uint32_t grace = (plen >= 4) ? get_u32_le(pl) : 350;
        start_kill_and_exit(st, grace);
        break;
    }
    case C2S_ACK_EXIT: {
        if (!st->child_alive) {
            st->should_exit = true;
        }
        break;
    }
    case C2S_SET_META: {
        if (plen >= 2 && plen < sizeof(st->meta_json) &&
            pl[0] == '{' && pl[plen - 1] == '}') {
            memcpy(st->meta_json, pl, plen);
            st->meta_json[plen] = '\0';
            handle_get_meta(st, c);
        } else {
            const char *msg = "invalid meta json";
            send_frame(st, c, S2C_ERROR, 0, msg, (uint32_t)strlen(msg));
        }
        break;
    }
    default: {
        const char *msg = "unknown frame type";
        send_frame(st, c, S2C_ERROR, 0, msg, (uint32_t)strlen(msg));
        break;
    }
    }
}

static void flush_pty_write(ShimState *st);

static void parse_client_frames_ex(ShimState *st, Client *c, bool ignore_high_water) {
    while (c->fd >= 0 && buf_avail(&c->in_buf) >= FRAME_HDR_LEN) {
        const uint8_t *p = c->in_buf.data + c->in_buf.head;
        uint8_t ftype = p[0];
        uint32_t plen = get_u32_le(p + 4);
        if (plen > MAX_FRAME_PAYLOAD) {
            const char *msg = "frame payload exceeds limit";
            fprintf(stderr, "kore-pty-shim: %s (%u > %u); closing client\n",
                    msg, plen, (unsigned)MAX_FRAME_PAYLOAD);
            buf_free(&c->in_buf);
            c->peer_eof = true;
            c->close_after_flush = true;
            send_frame(st, c, S2C_ERROR, 0, msg, (uint32_t)strlen(msg));
            return;
        }
        if (buf_avail(&c->in_buf) < FRAME_HDR_LEN + (size_t)plen) break;
        if (ftype == C2S_INPUT && st->master_fd >= 0 && plen > 0) {
            size_t queued = buf_avail(&st->pty_out);
            bool above_hw = !ignore_high_water && queued >= PTY_OUT_HIGH_WATER && queued > 0;
            if (above_hw || queued + (size_t)plen > MAX_PTY_OUTBUF) {
                /* Pause parsing in strict FIFO order until master_fd drains pty_out. */
                update_client_events(st, c);
                break;
            }
        }
        /* Copy payload out before dispatch in case dispatch frees/closes client */
        uint8_t *pl_copy = NULL;
        if (plen > 0) {
            pl_copy = (uint8_t *)malloc(plen);
            if (!pl_copy) {
                close_client(st, c);
                return;
            }
            memcpy(pl_copy, p + FRAME_HDR_LEN, plen);
        }
        buf_consume(&c->in_buf, FRAME_HDR_LEN + (size_t)plen);
        dispatch_client_frame(st, c, ftype, pl_copy, plen);
        free(pl_copy);
    }
}

static void parse_client_frames(ShimState *st, Client *c) {
    parse_client_frames_ex(st, c, false);
}

/* Drain unread socket bytes up to max_inbuf ignoring high-water, and flush
 * complete buffered frames into pty_out (up to MAX_PTY_OUTBUF) before a peer
 * EOF/HUP/re-attach tears down the client connection. */
static void drain_client_before_close(ShimState *st, Client *c) {
    if (c->fd < 0) return;
    uint8_t tmp[65536];
    const size_t max_inbuf = MAX_FRAME_PAYLOAD + FRAME_HDR_LEN + sizeof(tmp);
    while (c->fd >= 0 && buf_avail(&c->in_buf) + sizeof(tmp) <= max_inbuf) {
        ssize_t n = read(c->fd, tmp, sizeof(tmp));
        if (n > 0) {
            if (!buf_append(&c->in_buf, tmp, (size_t)n, max_inbuf)) {
                break;
            }
            parse_client_frames_ex(st, c, true);
        } else if (n == 0) {
            c->peer_eof = true;
            break;
        } else {
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            c->peer_eof = true;
            break;
        }
    }
    if (c->fd >= 0) {
        parse_client_frames_ex(st, c, true);
    }
    if (st->master_fd >= 0 && buf_avail(&st->pty_out) > 0) {
        flush_pty_write(st);
    }
}

static void on_client_readable(ShimState *st, Client *c) {
    uint8_t tmp[65536];
    bool peer_eof = false;
    size_t total_read = 0;
    const size_t max_read_per_tick = 1024 * 1024;
    const size_t max_inbuf = MAX_FRAME_PAYLOAD + FRAME_HDR_LEN + sizeof(tmp);
    while (c->fd >= 0 && total_read < max_read_per_tick &&
           !(c->attached && pty_input_paused(st))) {
        ssize_t n = read(c->fd, tmp, sizeof(tmp));
        if (n > 0) {
            total_read += (size_t)n;
            if (!buf_append(&c->in_buf, tmp, (size_t)n, max_inbuf)) {
                close_client(st, c);
                return;
            }
            parse_client_frames(st, c);
            if (c->fd < 0) return;
        } else if (n == 0) {
            peer_eof = true;
            break;
        } else {
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            if (errno == EINTR) continue;
            peer_eof = true;
            break;
        }
    }

    if (c->fd >= 0) {
        parse_client_frames(st, c);
    }
    if (st->master_fd >= 0 && buf_avail(&st->pty_out) > 0) {
        flush_pty_write(st);
    }
    if (c->fd >= 0) {
        if (peer_eof) {
            c->peer_eof = true;
        }
        if (c->peer_eof && buf_avail(&c->in_buf) == 0) {
            if (buf_avail(&c->out_buf) > 0 || c->replaying) {
                c->close_after_flush = true;
                update_client_events(st, c);
            } else {
                close_client(st, c);
            }
        } else {
            update_client_events(st, c);
        }
    }
}

static void on_client_writable(ShimState *st, Client *c) {
    while (c->fd >= 0 && buf_avail(&c->out_buf) > 0) {
        ssize_t n = send(c->fd, c->out_buf.data + c->out_buf.head,
                         buf_avail(&c->out_buf), MSG_NOSIGNAL);
        if (n > 0) {
            buf_consume(&c->out_buf, (size_t)n);
        } else if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            break;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            close_client(st, c);
            return;
        }
    }
    if (c->fd >= 0 && c->replaying) {
        pump_client_replay(st, c);
    }
    if (c->fd >= 0) {
        if (buf_avail(&c->out_buf) == 0 && !c->replaying && c->close_after_flush) {
            close_client(st, c);
        } else {
            update_client_events(st, c);
        }
    }
}

static void accept_clients(ShimState *st) {
    for (;;) {
        int cfd = accept4(st->listen_fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
        if (cfd < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            if (errno == EINTR) continue;
            break;
        }
        Client *slot = NULL;
        for (int i = 0; i < MAX_CLIENTS; i++) {
            if (st->clients[i].fd < 0) {
                slot = &st->clients[i];
                break;
            }
        }
        if (!slot) {
            /* Evict a non-attached probe client if full */
            for (int i = 0; i < MAX_CLIENTS; i++) {
                if (st->clients[i].fd >= 0 && !st->clients[i].attached) {
                    close_client(st, &st->clients[i]);
                    slot = &st->clients[i];
                    break;
                }
            }
        }
        if (!slot) {
            close(cfd);
            continue;
        }
        memset(slot, 0, sizeof(*slot));
        slot->fd = cfd;
        update_client_events(st, slot);
    }
}

static void close_master_fd(ShimState *st) {
    if (st->master_fd < 0) return;
    epoll_ctl(st->ep_fd, EPOLL_CTL_DEL, st->master_fd, NULL);
    close(st->master_fd);
    st->master_fd = -1;
    buf_free(&st->pty_out);
    /* Resume any client whose input parsing was paused waiting on master_fd. */
    for (int i = 0; i < MAX_CLIENTS; i++) {
        Client *c = &st->clients[i];
        if (c->fd >= 0 && buf_avail(&c->in_buf) > 0) {
            parse_client_frames(st, c);
        }
        if (c->fd >= 0 && c->peer_eof && buf_avail(&c->in_buf) == 0) {
            if (buf_avail(&c->out_buf) > 0 || c->replaying) {
                c->close_after_flush = true;
            } else {
                close_client(st, c);
            }
        }
    }
    update_all_client_events(st);
}

static void drain_pty_master(ShimState *st, bool is_final_drain) {
    if (st->master_fd < 0) return;
    uint8_t buf[65536];
    size_t total = 0;
    size_t limit = is_final_drain ? (512 * 1024) : (256 * 1024);
    while (total < limit) {
        ssize_t n = read(st->master_fd, buf, sizeof(buf));
        if (n > 0) {
            total += (size_t)n;
            ring_append(st, buf, (size_t)n);
            if (st->attached_client != NULL && st->attached_client->fd >= 0) {
                if (st->attached_client->replaying) {
                    st->attached_client->replay_end_seq = st->head_seq;
                    pump_client_replay(st, st->attached_client);
                } else {
                    send_data_frame(st, st->attached_client, st->head_seq, buf, (size_t)n);
                }
            }
        } else if (n == 0) {
            close_master_fd(st);
            break;
        } else {
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            if (errno == EINTR) continue;
            /* EIO on Linux PTY master means slave closed */
            close_master_fd(st);
            break;
        }
    }
}

static void flush_pty_write(ShimState *st) {
    for (int pass = 0; pass < 2; pass++) {
        while (st->master_fd >= 0 && buf_avail(&st->pty_out) > 0) {
            ssize_t n = write(st->master_fd, st->pty_out.data + st->pty_out.head,
                              buf_avail(&st->pty_out));
            if (n > 0) {
                buf_consume(&st->pty_out, (size_t)n);
            } else if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                break;
            } else if (n < 0 && errno == EINTR) {
                continue;
            } else {
                close_master_fd(st);
                return;
            }
        }
        update_pty_events(st);
        if (pty_input_paused(st)) {
            break;
        }
        bool parsed_more = false;
        for (int i = 0; i < MAX_CLIENTS; i++) {
            Client *c = &st->clients[i];
            if (c->fd >= 0 && buf_avail(&c->in_buf) > 0) {
                size_t before = buf_avail(&c->in_buf);
                parse_client_frames(st, c);
                if (c->fd >= 0 && buf_avail(&c->in_buf) < before) {
                    parsed_more = true;
                }
            }
            if (c->fd >= 0 && c->peer_eof && buf_avail(&c->in_buf) == 0) {
                if (buf_avail(&c->out_buf) > 0 || c->replaying) {
                    c->close_after_flush = true;
                } else {
                    close_client(st, c);
                }
            }
        }
        if (!parsed_more || buf_avail(&st->pty_out) == 0) {
            break;
        }
    }
    update_all_client_events(st);
}

static void reap_child(ShimState *st) {
    if (!st->child_alive || st->child_pid <= 1) return;
    int status = 0;
    pid_t r = waitpid(st->child_pid, &status, WNOHANG);
    if (r == st->child_pid) {
        drain_pty_master(st, true);
        close_master_fd(st);
        st->child_alive = false;
        if (WIFEXITED(status)) {
            st->exit_code = WEXITSTATUS(status);
        } else if (WIFSIGNALED(status)) {
            st->exit_code = -WTERMSIG(status);
        } else {
            st->exit_code = 0;
        }
        st->exited_at_ms = monotonic_ms();
        if (st->attached_client != NULL && st->attached_client->fd >= 0) {
            if (st->attached_client->replaying) {
                st->attached_client->replay_send_exited = true;
                pump_client_replay(st, st->attached_client);
            } else {
                send_exited_frame(st, st->attached_client);
            }
        }
        if (st->killing) {
            st->should_exit = true;
        }
    } else if (r < 0 && errno == ECHILD) {
        st->child_alive = false;
        st->exited_at_ms = monotonic_ms();
        if (st->killing) st->should_exit = true;
    }
}

int main(int argc, char **argv) {
    ShimState st;
    memset(&st, 0, sizeof(st));
    st.ep_fd = -1;
    st.listen_fd = -1;
    st.master_fd = -1;
    st.cols = 120;
    st.rows = 36;
    st.ring_cap = 4 * 1024 * 1024;
    for (int i = 0; i < MAX_CLIENTS; i++) st.clients[i].fd = -1;

    const char *cwd = NULL;
    int cmd_idx = -1;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--") == 0) {
            cmd_idx = i + 1;
            break;
        } else if (strcmp(argv[i], "--sock") == 0 && i + 1 < argc) {
            snprintf(st.sock_path, sizeof(st.sock_path), "%s", argv[++i]);
        } else if (strcmp(argv[i], "--cols") == 0 && i + 1 < argc) {
            st.cols = (uint16_t)atoi(argv[++i]);
        } else if (strcmp(argv[i], "--rows") == 0 && i + 1 < argc) {
            st.rows = (uint16_t)atoi(argv[++i]);
        } else if (strcmp(argv[i], "--px-w") == 0 && i + 1 < argc) {
            st.px_w = (uint16_t)atoi(argv[++i]);
        } else if (strcmp(argv[i], "--px-h") == 0 && i + 1 < argc) {
            st.px_h = (uint16_t)atoi(argv[++i]);
        } else if (strcmp(argv[i], "--cwd") == 0 && i + 1 < argc) {
            cwd = argv[++i];
        } else if (strcmp(argv[i], "--ring-bytes") == 0 && i + 1 < argc) {
            long rb = atol(argv[++i]);
            if (rb >= 65536 && rb <= 64 * 1024 * 1024) st.ring_cap = (size_t)rb;
        } else if (strcmp(argv[i], "--meta-json") == 0 && i + 1 < argc) {
            const char *mj = argv[++i];
            while (*mj == ' ' || *mj == '\t' || *mj == '\r' || *mj == '\n') mj++;
            size_t mlen = strlen(mj);
            while (mlen > 0 && (mj[mlen - 1] == ' ' || mj[mlen - 1] == '\t' ||
                                mj[mlen - 1] == '\r' || mj[mlen - 1] == '\n')) {
                mlen--;
            }
            if (mlen >= 2 && mlen < sizeof(st.meta_json) &&
                mj[0] == '{' && mj[mlen - 1] == '}') {
                memcpy(st.meta_json, mj, mlen);
                st.meta_json[mlen] = '\0';
            } else {
                snprintf(st.meta_json, sizeof(st.meta_json), "{}");
            }
        }
    }

    if (!st.sock_path[0] || cmd_idx < 0 || cmd_idx >= argc) {
        fprintf(stderr, "kore-pty-shim: missing --sock or -- <cmd>\n");
        return 2;
    }
    if (st.cols < 2) st.cols = 2;
    if (st.rows < 1) st.rows = 1;

    /* Double-fork so the shim reparents cleanly to PID 1 / subreaper with zero zombies */
    int rpipe[2] = {-1, -1};
    if (pipe2(rpipe, O_CLOEXEC) != 0) {
        perror("pipe2 ready");
        return 1;
    }
    pid_t dpid = fork();
    if (dpid < 0) {
        perror("fork daemonize");
        return 1;
    }
    if (dpid > 0) {
        close(rpipe[1]);
        char rbuf[4096];
        size_t total = 0;
        while (total + 1 < sizeof(rbuf)) {
            ssize_t r = read(rpipe[0], rbuf + total, sizeof(rbuf) - 1 - total);
            if (r <= 0) break;
            total += (size_t)r;
            if (memchr(rbuf, '\n', total)) break;
        }
        close(rpipe[0]);
        if (total == 0) return 1;
        ssize_t wr = write(STDOUT_FILENO, rbuf, total);
        (void)wr;
        return 0;
    }
    close(rpipe[0]);
    setsid();

    signal(SIGPIPE, SIG_IGN);

    if (pipe2(g_sig_pipe, O_NONBLOCK | O_CLOEXEC) != 0) {
        perror("pipe2");
        return 1;
    }
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = sigchld_handler;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGCHLD, &sa, NULL);

    /* Bind listening Unix socket BEFORE fork (SOCK_CLOEXEC prevents inheritance) */
    st.listen_fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    if (st.listen_fd < 0) {
        perror("socket");
        return 1;
    }
#ifdef __APPLE__
    kore_set_fd_flags(st.listen_fd, true, true);
#endif
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    if (strlen(st.sock_path) >= sizeof(addr.sun_path)) {
        fprintf(stderr, "kore-pty-shim: socket path too long: %s\n", st.sock_path);
        return 2;
    }
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", st.sock_path);
    unlink(st.sock_path);
    mode_t prev_umask = umask(0077);
    int bind_rc = bind(st.listen_fd, (struct sockaddr *)&addr, sizeof(addr));
    int bind_err = errno;
    umask(prev_umask);
    if (bind_rc != 0) {
        errno = bind_err;
        perror("bind");
        return 1;
    }
    chmod(st.sock_path, 0600);
    struct stat bound_st;
    if (lstat(st.sock_path, &bound_st) == 0) {
        st.bound_dev = bound_st.st_dev;
        st.bound_ino = bound_st.st_ino;
        st.has_bound_inode = true;
    }
    if (listen(st.listen_fd, 16) != 0) {
        perror("listen");
        unlink_owned_socket(&st);
        return 1;
    }

    st.ring = (uint8_t *)malloc(st.ring_cap);
    if (!st.ring) {
        perror("malloc ring");
        unlink_owned_socket(&st);
        return 1;
    }

    /* Open PTY & fork child */
    struct winsize ws;
    memset(&ws, 0, sizeof(ws));
    ws.ws_col = st.cols;
    ws.ws_row = st.rows;
    ws.ws_xpixel = st.px_w;
    ws.ws_ypixel = st.px_h;

    int slave_fd = -1;
    if (openpty(&st.master_fd, &slave_fd, NULL, NULL, &ws) != 0) {
        perror("openpty");
        unlink_owned_socket(&st);
        return 1;
    }
    fcntl(st.master_fd, F_SETFD, FD_CLOEXEC);
    int mflags = fcntl(st.master_fd, F_GETFL, 0);
    if (mflags >= 0) fcntl(st.master_fd, F_SETFL, mflags | O_NONBLOCK);

    pid_t pid = fork();
    if (pid < 0) {
        perror("fork");
        close(slave_fd);
        close(st.master_fd);
        unlink_owned_socket(&st);
        return 1;
    }
    if (pid == 0) {
        /* Child process */
        close(st.master_fd);
        signal(SIGPIPE, SIG_DFL);
        signal(SIGCHLD, SIG_DFL);
        signal(SIGHUP, SIG_DFL);
        signal(SIGINT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
        if (setsid() < 0) _exit(126);
        ioctl(slave_fd, TIOCSCTTY, 0);
        if (dup2(slave_fd, STDIN_FILENO) < 0 ||
            dup2(slave_fd, STDOUT_FILENO) < 0 ||
            dup2(slave_fd, STDERR_FILENO) < 0) {
            _exit(126);
        }
        if (slave_fd > 2) close(slave_fd);
        if (cwd && cwd[0]) {
            if (chdir(cwd) != 0) {
                /* Best-effort fallback to HOME or / */
                const char *home = getenv("HOME");
                if (!home || chdir(home) != 0) {
                    int r = chdir("/");
                    (void)r;
                }
            }
        }
        execvp(argv[cmd_idx], &argv[cmd_idx]);
        _exit(127);
    }

    close(slave_fd);
    st.child_pid = pid;
    st.child_alive = true;
    st.child_start_ticks = read_pid_start_ticks(pid);

    /* Emit 1-line JSON readiness handshake on ready pipe, then detach stdio to /dev/null */
    char esc_sock[sizeof(st.sock_path) * 6 + 1];
    json_escape_str(st.sock_path, esc_sock, sizeof(esc_sock));
    char ready_msg[2048];
    int rlen = snprintf(
        ready_msg,
        sizeof(ready_msg),
        "{\"ok\":true,\"shim_pid\":%d,\"child_pid\":%d,\"child_start_ticks\":%" PRIu64 ",\"sock\":\"%s\"}\n",
        (int)getpid(), (int)st.child_pid, st.child_start_ticks, esc_sock
    );
    if (rlen > 0 && (size_t)rlen < sizeof(ready_msg)) {
        ssize_t wr = write(rpipe[1], ready_msg, (size_t)rlen);
        (void)wr;
    }
    close(rpipe[1]);

    int devnull = open("/dev/null", O_RDWR);
    if (devnull >= 0) {
        dup2(devnull, STDIN_FILENO);
        dup2(devnull, STDOUT_FILENO);
        dup2(devnull, STDERR_FILENO);
        if (devnull > 2) close(devnull);
    }

    /* Set up epoll */
    st.ep_fd = epoll_create1(EPOLL_CLOEXEC);
    if (st.ep_fd < 0) {
        unlink_owned_socket(&st);
        return 1;
    }
    epoll_mod_fd(st.ep_fd, st.listen_fd, EPOLLIN, &st.listen_fd);
    epoll_mod_fd(st.ep_fd, g_sig_pipe[0], EPOLLIN, &g_sig_pipe[0]);
    update_pty_events(&st);

    struct epoll_event events[32];
    while (!st.should_exit) {
        int timeout_ms = (st.killing || !st.child_alive) ? 50 : 250;
        int nfds = epoll_wait(st.ep_fd, events, 32, timeout_ms);
        if (nfds < 0) {
            if (errno == EINTR) continue;
            break;
        }
        for (int i = 0; i < nfds; i++) {
            void *ptr = events[i].data.ptr;
            uint32_t ev = events[i].events;
            if (ptr == &st.listen_fd) {
                accept_clients(&st);
            } else if (ptr == &g_sig_pipe[0]) {
                uint8_t drain[64];
                while (read(g_sig_pipe[0], drain, sizeof(drain)) > 0) {}
                reap_child(&st);
            } else if (ptr == &st.master_fd) {
                if (ev & (EPOLLIN | EPOLLHUP | EPOLLERR)) {
                    drain_pty_master(&st, false);
                }
                if ((ev & EPOLLOUT) && st.master_fd >= 0) {
                    flush_pty_write(&st);
                }
            } else {
                Client *c = (Client *)ptr;
                if (c->fd >= 0 && (ev & EPOLLIN)) {
                    on_client_readable(&st, c);
                }
                if (c->fd >= 0 && (ev & (EPOLLRDHUP | EPOLLHUP | EPOLLERR))) {
                    drain_client_before_close(&st, c);
                    if (c->fd >= 0) {
                        c->peer_eof = true;
                        if ((ev & (EPOLLHUP | EPOLLERR)) && buf_avail(&c->in_buf) == 0) {
                            close_client(&st, c);
                        } else if (buf_avail(&c->in_buf) == 0 &&
                                   buf_avail(&c->out_buf) == 0 && !c->replaying) {
                            close_client(&st, c);
                        } else {
                            if (buf_avail(&c->in_buf) == 0) {
                                c->close_after_flush = true;
                            }
                            update_client_events(&st, c);
                        }
                    }
                }
                if (c->fd >= 0 && (ev & EPOLLOUT)) {
                    on_client_writable(&st, c);
                }
            }
        }

        /* Periodic reap & kill escalation */
        if (st.child_alive) {
            reap_child(&st);
            if (st.child_alive && st.killing && monotonic_ms() >= st.kill_deadline_ms) {
                send_signal_to_child(&st, SIGKILL, true);
                st.kill_deadline_ms = monotonic_ms() + 250;
                reap_child(&st);
            }
        } else {
            /* Child exited: retain socket until ACK_EXIT or EXIT_RETAIN_MS */
            if (st.killing) {
                st.should_exit = true;
            } else if (monotonic_ms() - st.exited_at_ms >= EXIT_RETAIN_MS) {
                st.should_exit = true;
            }
        }
    }

    for (int i = 0; i < MAX_CLIENTS; i++) close_client(&st, &st.clients[i]);
    if (st.master_fd >= 0) close(st.master_fd);
    if (st.listen_fd >= 0) close(st.listen_fd);
#ifndef __APPLE__
    if (st.ep_fd >= 0) close(st.ep_fd);
#endif
    if (g_sig_pipe[0] >= 0) close(g_sig_pipe[0]);
    if (g_sig_pipe[1] >= 0) close(g_sig_pipe[1]);
    unlink_owned_socket(&st);
    free(st.ring);
    buf_free(&st.pty_out);
    return 0;
}
