#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define DEFAULT_PORT "48991"
#define MAX_RESPONSE_BYTES (16 * 1024 * 1024)

typedef struct {
  char *data;
  size_t len;
  size_t cap;
} Buffer;

typedef struct {
  char *line;
} Request;

static pthread_mutex_t output_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t count_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t count_cond = PTHREAD_COND_INITIALIZER;
static size_t in_flight;
static const char *port;
static const char *lsp_home;

static int contains_case_insensitive(const char *text, size_t text_len, const char *needle) {
  size_t len = strlen(needle);
  if (len > text_len) return 0;
  for (size_t i = 0; i <= text_len - len; i++) {
    if (strncasecmp(text + i, needle, len) == 0) return 1;
  }
  return 0;
}

static int buffer_append(Buffer *buffer, const char *data, size_t len) {
  if (len > MAX_RESPONSE_BYTES - buffer->len) return -1;
  size_t needed = buffer->len + len + 1;
  if (needed > buffer->cap) {
    size_t cap = buffer->cap ? buffer->cap : 4096;
    while (cap < needed) cap *= 2;
    char *next = realloc(buffer->data, cap);
    if (!next) return -1;
    buffer->data = next;
    buffer->cap = cap;
  }
  memcpy(buffer->data + buffer->len, data, len);
  buffer->len += len;
  buffer->data[buffer->len] = '\0';
  return 0;
}

static int write_all(int fd, const char *data, size_t len) {
  size_t offset = 0;
  while (offset < len) {
    ssize_t written = write(fd, data + offset, len - offset);
    if (written < 0) {
      if (errno == EINTR) continue;
      return -1;
    }
    offset += (size_t)written;
  }
  return 0;
}

static void write_message(const char *message, size_t len) {
  pthread_mutex_lock(&output_mutex);
  (void)write_all(STDOUT_FILENO, message, len);
  (void)write_all(STDOUT_FILENO, "\n", 1);
  pthread_mutex_unlock(&output_mutex);
}

static void skip_space(const char **cursor) {
  while (**cursor == ' ' || **cursor == '\t' || **cursor == '\r' || **cursor == '\n') (*cursor)++;
}

static int parse_string(const char **cursor) {
  if (**cursor != '"') return -1;
  (*cursor)++;
  while (**cursor) {
    unsigned char c = (unsigned char)*(*cursor)++;
    if (c == '"') return 0;
    if (c < 0x20) return -1;
    if (c == '\\') {
      if (**cursor == '\0') return -1;
      char escaped = *(*cursor)++;
      if (escaped == 'u') {
        for (int i = 0; i < 4; i++) {
          if (**cursor == '\0') return -1;
          char h = *(*cursor)++;
          if (!((h >= '0' && h <= '9') || (h >= 'a' && h <= 'f') || (h >= 'A' && h <= 'F'))) return -1;
        }
      } else if (!strchr("\"\\/bfnrt", escaped)) {
        return -1;
      }
    }
  }
  return -1;
}

static int parse_value(const char **cursor, unsigned depth) {
  if (depth > 128) return -1;
  skip_space(cursor);
  if (**cursor == '"') return parse_string(cursor);
  if (**cursor == '{') {
    (*cursor)++;
    skip_space(cursor);
    if (**cursor == '}') {
      (*cursor)++;
      return 0;
    }
    for (;;) {
      if (parse_string(cursor) != 0) return -1;
      skip_space(cursor);
      if (*(*cursor)++ != ':') return -1;
      if (parse_value(cursor, depth + 1) != 0) return -1;
      skip_space(cursor);
      if (**cursor == '}') {
        (*cursor)++;
        return 0;
      }
      if (*(*cursor)++ != ',') return -1;
      skip_space(cursor);
    }
  }
  if (**cursor == '[') {
    (*cursor)++;
    skip_space(cursor);
    if (**cursor == ']') {
      (*cursor)++;
      return 0;
    }
    for (;;) {
      if (parse_value(cursor, depth + 1) != 0) return -1;
      skip_space(cursor);
      if (**cursor == ']') {
        (*cursor)++;
        return 0;
      }
      if (*(*cursor)++ != ',') return -1;
    }
  }
  if (**cursor == '-' || (**cursor >= '0' && **cursor <= '9')) {
    if (**cursor == '-') (*cursor)++;
    if (**cursor == '0') {
      (*cursor)++;
    } else {
      if (**cursor < '1' || **cursor > '9') return -1;
      while (**cursor >= '0' && **cursor <= '9') (*cursor)++;
    }
    if (**cursor == '.') {
      (*cursor)++;
      if (**cursor < '0' || **cursor > '9') return -1;
      while (**cursor >= '0' && **cursor <= '9') (*cursor)++;
    }
    if (**cursor == 'e' || **cursor == 'E') {
      (*cursor)++;
      if (**cursor == '+' || **cursor == '-') (*cursor)++;
      if (**cursor < '0' || **cursor > '9') return -1;
      while (**cursor >= '0' && **cursor <= '9') (*cursor)++;
    }
    return 0;
  }
  if (strncmp(*cursor, "true", 4) == 0 || strncmp(*cursor, "null", 4) == 0) {
    *cursor += 4;
    return 0;
  }
  if (strncmp(*cursor, "false", 5) == 0) {
    *cursor += 5;
    return 0;
  }
  return -1;
}

static int valid_json(const char *text, size_t len) {
  const char *cursor = text;
  const char *end = text + len;
  skip_space(&cursor);
  if (parse_value(&cursor, 0) != 0) return 0;
  skip_space(&cursor);
  return cursor == end;
}

static int raw_id(const char *json, char *id, size_t id_cap) {
  const char *cursor = json;
  skip_space(&cursor);
  if (*cursor++ != '{') return 0;
  skip_space(&cursor);
  while (*cursor && *cursor != '}') {
    const char *key_start = cursor;
    if (parse_string(&cursor) != 0) return 0;
    const char *key_end = cursor;
    skip_space(&cursor);
    if (*cursor++ != ':') return 0;
    skip_space(&cursor);
    if ((size_t)(key_end - key_start) == 4 && memcmp(key_start, "\"id\"", 4) == 0) {
      const char *value_start = cursor;
      if (*cursor == '"') {
        if (parse_string(&cursor) != 0) return 0;
      } else {
        while (*cursor && *cursor != ',' && *cursor != '}' && *cursor != ' ' &&
               *cursor != '\t' && *cursor != '\r' && *cursor != '\n') cursor++;
      }
      size_t len = (size_t)(cursor - value_start);
      if (!len || len + 1 > id_cap) return 0;
      memcpy(id, value_start, len);
      id[len] = '\0';
      return 1;
    }
    if (parse_value(&cursor, 0) != 0) return 0;
    skip_space(&cursor);
    if (*cursor == '}') break;
    if (*cursor++ != ',') return 0;
    skip_space(&cursor);
  }
  return 0;
}

static void emit_error(const char *id, const char *message) {
  char output[1024];
  int len = snprintf(output, sizeof(output),
                     "{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32000,\"message\":\"%s\"}}",
                     id, message);
  if (len > 0 && (size_t)len < sizeof(output)) write_message(output, (size_t)len);
}

static void spawn_daemon(void) {
  if (!lsp_home || !*lsp_home) return;
  char daemon_path[4096];
  int n = snprintf(daemon_path, sizeof(daemon_path), "%s/daemon.mjs", lsp_home);
  if (n <= 0 || (size_t)n >= sizeof(daemon_path) || access(daemon_path, R_OK) != 0) return;
  pid_t pid = fork();
  if (pid != 0) return;
  (void)setsid();
  int devnull = open("/dev/null", O_RDWR);
  if (devnull >= 0) {
    (void)dup2(devnull, STDIN_FILENO);
    (void)dup2(devnull, STDOUT_FILENO);
    (void)dup2(devnull, STDERR_FILENO);
    if (devnull > STDERR_FILENO) close(devnull);
  }
  execlp("node", "node", daemon_path, (char *)NULL);
  _exit(127);
}

static int connect_server(void) {
  struct addrinfo hints;
  memset(&hints, 0, sizeof(hints));
  hints.ai_family = AF_INET;
  hints.ai_socktype = SOCK_STREAM;
  struct addrinfo *addresses = NULL;
  if (getaddrinfo("127.0.0.1", port, &hints, &addresses) != 0) return -1;
  int fd = -1;
  for (struct addrinfo *address = addresses; address; address = address->ai_next) {
    fd = socket(address->ai_family, address->ai_socktype, address->ai_protocol);
    if (fd < 0) continue;
    struct timeval timeout = { .tv_sec = 40, .tv_usec = 0 };
    (void)setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    (void)setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
    if (connect(fd, address->ai_addr, address->ai_addrlen) == 0) break;
    close(fd);
    fd = -1;
  }
  freeaddrinfo(addresses);
  return fd;
}

static int connect_with_retry(void) {
  int fd = connect_server();
  if (fd >= 0) return fd;
  spawn_daemon();
  for (int attempt = 0; attempt < 50; attempt++) {
    struct timespec pause = { .tv_sec = 0, .tv_nsec = 100000000 };
    (void)nanosleep(&pause, NULL);
    fd = connect_server();
    if (fd >= 0) return fd;
  }
  return -1;
}

static int send_request(int fd, const char *line, size_t len) {
  char header[512];
  int header_len = snprintf(header, sizeof(header),
                            "POST /mcp HTTP/1.0\r\nHost: 127.0.0.1:%s\r\n"
                            "Content-Type: application/json\r\n"
                            "Accept: application/json, text/event-stream\r\n"
                            "Content-Length: %zu\r\nConnection: close\r\n\r\n",
                            port, len);
  if (header_len <= 0 || (size_t)header_len >= sizeof(header)) return -1;
  return write_all(fd, header, (size_t)header_len) || write_all(fd, line, len) ? -1 : 0;
}

static int read_http(int fd, int *status, char *content_type, size_t content_type_cap, Buffer *body) {
  Buffer response = {0};
  char chunk[8192];
  for (;;) {
    ssize_t n = read(fd, chunk, sizeof(chunk));
    if (n < 0) {
      if (errno == EINTR) continue;
      free(response.data);
      return -1;
    }
    if (n == 0) break;
    if (buffer_append(&response, chunk, (size_t)n) != 0) {
      free(response.data);
      return -1;
    }
  }
  const char *header_end = response.data ? strstr(response.data, "\r\n\r\n") : NULL;
  if (!header_end || sscanf(response.data, "HTTP/%*u.%*u %d", status) != 1) {
    free(response.data);
    return -1;
  }
  const char *line = strstr(response.data, "\r\n");
  if (!line) {
    free(response.data);
    return -1;
  }
  line += 2;
  int chunked = 0;
  while (line < header_end) {
    const char *end = strstr(line, "\r\n");
    if (!end || end > header_end) break;
    size_t line_len = (size_t)(end - line);
    if (line_len > 14 && strncasecmp(line, "Content-Type:", 13) == 0) {
      const char *value = line + 13;
      while (value < end && (*value == ' ' || *value == '\t')) value++;
      size_t value_len = (size_t)(end - value);
      if (value_len >= content_type_cap) value_len = content_type_cap - 1;
      memcpy(content_type, value, value_len);
      content_type[value_len] = '\0';
    } else if (line_len > 17 && strncasecmp(line, "Transfer-Encoding:", 18) == 0 &&
               contains_case_insensitive(line + 18, line_len - 18, "chunked")) {
      chunked = 1;
    }
    line = end + 2;
  }
  const char *payload = header_end + 4;
  size_t payload_len = (size_t)(response.data + response.len - payload);
  if (!chunked) {
    int result = buffer_append(body, payload, payload_len);
    free(response.data);
    return result;
  }
  size_t offset = 0;
  while (offset < payload_len) {
    char *end = NULL;
    for (size_t i = offset; i + 1 < payload_len; i++) {
      if (payload[i] == '\r' && payload[i + 1] == '\n') {
        end = (char *)payload + i;
        break;
      }
    }
    if (!end) break;
    char size_text[32];
    size_t size_len = (size_t)(end - (payload + offset));
    if (!size_len || size_len >= sizeof(size_text)) break;
    memcpy(size_text, payload + offset, size_len);
    size_text[size_len] = '\0';
    char *tail = NULL;
    unsigned long chunk_size = strtoul(size_text, &tail, 16);
    if (tail == size_text || (*tail && *tail != ';')) break;
    offset += size_len + 2;
    if (chunk_size == 0) break;
    if (chunk_size > payload_len - offset || buffer_append(body, payload + offset, chunk_size) != 0) break;
    offset += (size_t)chunk_size;
    if (payload_len - offset < 2 || memcmp(payload + offset, "\r\n", 2) != 0) break;
    offset += 2;
  }
  free(response.data);
  return 0;
}

static void emit_json_body(const char *data, size_t len, const char *id) {
  const char *start = data;
  while (len && (*start == ' ' || *start == '\t' || *start == '\r' || *start == '\n')) {
    start++;
    len--;
  }
  while (len && (start[len - 1] == ' ' || start[len - 1] == '\t' || start[len - 1] == '\r' || start[len - 1] == '\n')) len--;
  if (len && valid_json(start, len)) {
    write_message(start, len);
  } else if (id) {
    emit_error(id, "Invalid JSON response from LSP daemon");
  }
}

static void emit_sse_body(const char *data, size_t len, const char *id) {
  Buffer event = {0};
  size_t offset = 0;
  int saw_data = 0;
  while (offset <= len) {
    size_t end = offset;
    while (end < len && data[end] != '\n') end++;
    size_t line_len = end - offset;
    if (line_len && data[offset + line_len - 1] == '\r') line_len--;
    if (line_len == 0) {
      if (saw_data) {
        if (event.len && valid_json(event.data, event.len)) write_message(event.data, event.len);
        else if (id) emit_error(id, "Invalid event stream response from LSP daemon");
        event.len = 0;
        if (event.data) event.data[0] = '\0';
        saw_data = 0;
      }
    } else if (line_len >= 5 && memcmp(data + offset, "data:", 5) == 0) {
      size_t start = offset + 5;
      size_t payload_len = line_len - 5;
      if (payload_len && data[start] == ' ') {
        start++;
        payload_len--;
      }
      if (saw_data && buffer_append(&event, "\n", 1) != 0) break;
      if (buffer_append(&event, data + start, payload_len) != 0) break;
      saw_data = 1;
    }
    if (end == len) break;
    offset = end + 1;
  }
  if (saw_data) {
    if (event.len && valid_json(event.data, event.len)) write_message(event.data, event.len);
    else if (id) emit_error(id, "Invalid event stream response from LSP daemon");
  }
  free(event.data);
}

static void *process_request(void *opaque) {
  Request *request = opaque;
  char id[256];
  int has_id = raw_id(request->line, id, sizeof(id));
  int fd = connect_with_retry();
  if (fd < 0) {
    if (has_id) emit_error(id, "LSP daemon is unavailable");
  } else {
    int status = 0;
    char content_type[128] = {0};
    Buffer body = {0};
    if (send_request(fd, request->line, strlen(request->line)) != 0 ||
        read_http(fd, &status, content_type, sizeof(content_type), &body) != 0) {
      if (has_id) emit_error(id, "Failed to read response from LSP daemon");
    } else if (status == 202 && body.len == 0) {
      /* Notifications intentionally have no response. */
    } else if (status < 200 || status >= 300) {
      if (has_id) emit_error(id, "LSP daemon returned a non-success HTTP status");
    } else if (body.len != 0) {
      if (strncasecmp(content_type, "text/event-stream", 17) == 0) {
        emit_sse_body(body.data, body.len, has_id ? id : NULL);
      } else if (strncasecmp(content_type, "application/json", 16) == 0 || !content_type[0]) {
        emit_json_body(body.data, body.len, has_id ? id : NULL);
      } else if (has_id) {
        emit_error(id, "Unsupported response content type from LSP daemon");
      }
    } else if (has_id && status != 202) {
      emit_error(id, "Empty response from LSP daemon");
    }
    free(body.data);
    close(fd);
  }
  free(request->line);
  free(request);
  pthread_mutex_lock(&count_mutex);
  in_flight--;
  pthread_cond_broadcast(&count_cond);
  pthread_mutex_unlock(&count_mutex);
  return NULL;
}

static void ensure_daemon_at_startup(void) {
  int fd = connect_server();
  if (fd >= 0) close(fd);
  else spawn_daemon();
}

int main(void) {
  signal(SIGPIPE, SIG_IGN);
  port = getenv("AGY_LSP_PORT");
  if (!port || !*port) port = DEFAULT_PORT;
  lsp_home = getenv("AGY_LSP_HOME");
  if (!lsp_home || !*lsp_home) {
    const char *home = getenv("HOME");
    if (home && *home) {
      static char default_home[4096];
      int n = snprintf(default_home, sizeof(default_home), "%s/.local/share/agy-lsp", home);
      if (n > 0 && (size_t)n < sizeof(default_home)) lsp_home = default_home;
    }
  }
  ensure_daemon_at_startup();

  char *line = NULL;
  size_t capacity = 0;
  ssize_t len;
  while ((len = getline(&line, &capacity, stdin)) >= 0) {
    while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) len--;
    if (len == 0) continue;
    Request *request = malloc(sizeof(*request));
    if (!request) continue;
    request->line = strndup(line, (size_t)len);
    if (!request->line) {
      free(request);
      continue;
    }
    pthread_t thread;
    pthread_mutex_lock(&count_mutex);
    in_flight++;
    pthread_mutex_unlock(&count_mutex);
    if (pthread_create(&thread, NULL, process_request, request) != 0) {
      pthread_mutex_lock(&count_mutex);
      in_flight--;
      pthread_mutex_unlock(&count_mutex);
      free(request->line);
      free(request);
      continue;
    }
    pthread_detach(thread);
  }
  free(line);

  struct timespec deadline;
  (void)clock_gettime(CLOCK_REALTIME, &deadline);
  deadline.tv_sec += 60;
  pthread_mutex_lock(&count_mutex);
  while (in_flight != 0) {
    int result = pthread_cond_timedwait(&count_cond, &count_mutex, &deadline);
    if (result == ETIMEDOUT) break;
  }
  pthread_mutex_unlock(&count_mutex);
  return 0;
}
