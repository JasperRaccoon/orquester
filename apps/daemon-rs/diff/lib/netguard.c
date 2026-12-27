// LD_PRELOAD guard for every process the diff harness starts.
//
// It refuses, and logs to $DIFF_GUARD_LOG:
//  - any INET connection or datagram that does not go to loopback, DNS, and the live daemon's port;
//  - any unix socket outside $DIFF_GUARD_ROOT (docker, tailscaled, D-Bus, the live daemon's socket),
//    but for the display of an X server this very world started;
//  - a signal to a process older than the harness run ($DIFF_GUARD_TICKS, in clock ticks since boot).
// It also appends every process's own pid and start tick to $DIFF_GUARD_PIDS, which is the record the
// harness stops leftovers by: it never looks a process up by name.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define LIVE_DAEMON_PORT 47831

static void note(const char *what, const char *target) {
  const char *path = getenv("DIFF_GUARD_LOG");
  if (!path) return;
  int fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
  if (fd < 0) return;
  char line[512];
  int n = snprintf(line, sizeof line, "%s %s\n", what, target);
  if (n > (int)sizeof line) n = sizeof line;
  if (write(fd, line, n) < 0) { /* nothing to do */ }
  close(fd);
}

static unsigned long long started(pid_t pid);

// Whether who listens on the X socket `path` (/tmp/.X11-unix/X<n>) is a process this world recorded.
static int own_display(const char *path) {
  static const char dir[] = "/tmp/.X11-unix/X";
  static int (*real)(int, const struct sockaddr *, socklen_t);
  if (strncmp(path, dir, sizeof dir - 1) != 0) return 0;
  if (!real) real = dlsym(RTLD_NEXT, "connect");
  struct sockaddr_un at = { .sun_family = AF_UNIX };
  struct ucred peer = { 0 };
  socklen_t size = sizeof peer;
  snprintf(at.sun_path, sizeof at.sun_path, "%s", path);
  int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (fd < 0) return 0;
  int known = real(fd, (const struct sockaddr *)&at, sizeof at) == 0 && getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &size) == 0;
  close(fd);
  const char *pids = getenv("DIFF_GUARD_PIDS");
  FILE *file = known && peer.pid > 1 && pids ? fopen(pids, "re") : NULL;
  if (!file) return 0;
  int each;
  unsigned long long tick, now = started(peer.pid);
  for (known = 0; !known && fscanf(file, "%d %llu", &each, &tick) == 2;) known = each == peer.pid && tick == now;
  fclose(file);
  return known;
}

// 0 = allowed, else the errno to fail with.
static int refused(const struct sockaddr *addr, socklen_t len) {
  if (!addr || len < sizeof(sa_family_t)) return 0;
  char text[INET6_ADDRSTRLEN + 16] = "";
  int port = 0, loopback = 0;
  if (addr->sa_family == AF_INET) {
    const struct sockaddr_in *in = (const struct sockaddr_in *)addr;
    port = ntohs(in->sin_port);
    unsigned ip = ntohl(in->sin_addr.s_addr);
    loopback = (ip >> 24) == 127 || ip == 0;
    inet_ntop(AF_INET, &in->sin_addr, text, sizeof text);
  } else if (addr->sa_family == AF_INET6) {
    const struct sockaddr_in6 *in = (const struct sockaddr_in6 *)addr;
    port = ntohs(in->sin6_port);
    const unsigned char *b = in->sin6_addr.s6_addr;
    loopback = IN6_IS_ADDR_LOOPBACK(&in->sin6_addr) || IN6_IS_ADDR_UNSPECIFIED(&in->sin6_addr) ||
               (IN6_IS_ADDR_V4MAPPED(&in->sin6_addr) && b[12] == 127);
    inet_ntop(AF_INET6, &in->sin6_addr, text, sizeof text);
  } else if (addr->sa_family == AF_UNIX) {
    const struct sockaddr_un *un = (const struct sockaddr_un *)addr;
    const char *root = getenv("DIFF_GUARD_ROOT");
    if (len <= sizeof(sa_family_t)) return 0;
    if (un->sun_path[0] == '/' && root && strncmp(un->sun_path, root, strlen(root)) == 0) return 0;
    if (un->sun_path[0] != '/' && un->sun_path[0] != 0) return 0; // relative: below the caller's own cwd
    char name[sizeof un->sun_path + 1] = "";
    size_t size = len - offsetof(struct sockaddr_un, sun_path), skip = un->sun_path[0] == 0;
    if (size > skip && size - skip < sizeof name) memcpy(name, un->sun_path + skip, size - skip);
    if (own_display(name)) return 0;
    note("unix", un->sun_path[0] ? un->sun_path : "(abstract)");
    return ENOENT;
  } else {
    return 0;
  }
  if (loopback && port != 53 && port != LIVE_DAEMON_PORT) return 0;
  char line[96];
  snprintf(line, sizeof line, "%s:%d", text, port);
  note("inet", line);
  return loopback ? ECONNREFUSED : ENETUNREACH;
}

int connect(int fd, const struct sockaddr *addr, socklen_t len) {
  static int (*real)(int, const struct sockaddr *, socklen_t);
  if (!real) real = dlsym(RTLD_NEXT, "connect");
  int error = refused(addr, len);
  if (error) { errno = error; return -1; }
  return real(fd, addr, len);
}

ssize_t sendto(int fd, const void *buf, size_t n, int flags, const struct sockaddr *addr, socklen_t len) {
  static ssize_t (*real)(int, const void *, size_t, int, const struct sockaddr *, socklen_t);
  if (!real) real = dlsym(RTLD_NEXT, "sendto");
  int error = refused(addr, len);
  if (error) { errno = error; return -1; }
  return real(fd, buf, n, flags, addr, len);
}

ssize_t sendmsg(int fd, const struct msghdr *msg, int flags) {
  static ssize_t (*real)(int, const struct msghdr *, int);
  if (!real) real = dlsym(RTLD_NEXT, "sendmsg");
  int error = msg ? refused(msg->msg_name, msg->msg_namelen) : 0;
  if (error) { errno = error; return -1; }
  return real(fd, msg, flags);
}

int sendmmsg(int fd, struct mmsghdr *msgs, unsigned int n, int flags) {
  static int (*real)(int, struct mmsghdr *, unsigned int, int);
  if (!real) real = dlsym(RTLD_NEXT, "sendmmsg");
  for (unsigned int i = 0; i < n; i++) {
    int error = refused(msgs[i].msg_hdr.msg_name, msgs[i].msg_hdr.msg_namelen);
    if (error) { errno = error; return -1; }
  }
  return real(fd, msgs, n, flags);
}

int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
  static int (*real)(const char *, const char *, const struct addrinfo *, struct addrinfo **);
  if (!real) real = dlsym(RTLD_NEXT, "getaddrinfo");
  if (node && strcmp(node, "localhost") != 0 && strcmp(node, "ip6-localhost") != 0) {
    unsigned char buf[16];
    if (inet_pton(AF_INET, node, buf) != 1 && inet_pton(AF_INET6, node, buf) != 1) {
      note("dns", node);
      return EAI_AGAIN;
    }
  }
  return real(node, service, hints, res);
}

static unsigned long long started(pid_t pid) {
  char path[64], buf[1024];
  snprintf(path, sizeof path, "/proc/%d/stat", (int)pid);
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return ~0ULL;
  ssize_t n = read(fd, buf, sizeof buf - 1);
  close(fd);
  if (n <= 0) return ~0ULL;
  buf[n] = 0;
  char *p = strrchr(buf, ')');
  if (!p) return ~0ULL;
  // Field 22, counted from the state field (3) that follows the command name.
  for (int field = 2; field < 22; field++) {
    p = strchr(p + 1, ' ');
    if (!p) return ~0ULL;
  }
  return strtoull(p + 1, NULL, 10);
}

__attribute__((constructor)) static void record_pid(void) {
  const char *path = getenv("DIFF_GUARD_PIDS");
  if (!path) return;
  int fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
  if (fd < 0) return;
  char line[64];
  int n = snprintf(line, sizeof line, "%d %llu\n", (int)getpid(), started(getpid()));
  if (write(fd, line, n) < 0) { /* nothing to do */ }
  close(fd);
}

int kill(pid_t pid, int sig) {
  static int (*real)(pid_t, int);
  if (!real) real = dlsym(RTLD_NEXT, "kill");
  const char *since = getenv("DIFF_GUARD_TICKS");
  if (sig != 0 && since && pid != 0 && pid != getpid()) {
    pid_t target = pid < 0 ? -pid : pid;
    if (pid == -1 || target == 1 || started(target) < strtoull(since, NULL, 10)) {
      char line[64];
      snprintf(line, sizeof line, "%d signal %d", (int)pid, sig);
      note("kill", line);
      errno = EPERM;
      return -1;
    }
  }
  return real(pid, sig);
}
