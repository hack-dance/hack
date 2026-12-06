/*
 * Fake Docker client of the native Compose storage test fixture.
 *
 * The CLI under test starts this file as `docker`. It forwards its arguments,
 * and its standard input for `start`, to the fixture's loopback server as one
 * form-encoded POST. The server answers with HTTP status 400 plus the fake
 * Docker exit code and the fake Docker output as the body. This client writes
 * the body to standard output unchanged and exits with that code. Any
 * transport or protocol failure exits 98.
 *
 * tests/helpers/native-compose-storage-docker-client.ts compiles it once per
 * fixture with the server port in FAKE_DOCKER_PORT, says why it exists, and
 * keeps the shell client it must match.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef FAKE_DOCKER_PORT
#error "compile with -DFAKE_DOCKER_PORT=<fixture server port>"
#endif

#define FAILURE 98

struct buffer {
  char *data;
  size_t size;
  size_t capacity;
};

static void append(struct buffer *buffer, const char *data, size_t size) {
  if (buffer->size + size + 1 > buffer->capacity) {
    size_t capacity = buffer->capacity ? buffer->capacity : 4096;
    while (capacity < buffer->size + size + 1) {
      capacity *= 2;
    }
    char *grown = realloc(buffer->data, capacity);
    if (!grown) {
      exit(FAILURE);
    }
    buffer->data = grown;
    buffer->capacity = capacity;
  }
  memcpy(buffer->data + buffer->size, data, size);
  buffer->size += size;
  buffer->data[buffer->size] = '\0';
}

/* Percent-encode every byte that is not an ASCII letter or digit. */
static void append_field(struct buffer *body, const char *name,
                         const char *value, size_t size) {
  static const char hex[] = "0123456789ABCDEF";
  if (body->size) {
    append(body, "&", 1);
  }
  append(body, name, strlen(name));
  append(body, "=", 1);
  for (size_t index = 0; index < size; index++) {
    unsigned char byte = (unsigned char)value[index];
    if ((byte >= 'a' && byte <= 'z') || (byte >= 'A' && byte <= 'Z') ||
        (byte >= '0' && byte <= '9')) {
      append(body, (const char *)&byte, 1);
    } else {
      char encoded[3] = {'%', hex[byte >> 4], hex[byte & 15]};
      append(body, encoded, 3);
    }
  }
}

static void write_all(int descriptor, const char *data, size_t size) {
  while (size) {
    ssize_t written = write(descriptor, data, size);
    if (written < 0) {
      if (errno == EINTR) {
        continue;
      }
      exit(FAILURE);
    }
    data += written;
    size -= (size_t)written;
  }
}

/* Read once into `into`; return 0 at end of input. */
static int read_some(int descriptor, struct buffer *into) {
  char chunk[65536];
  for (;;) {
    ssize_t count = read(descriptor, chunk, sizeof chunk);
    if (count < 0) {
      if (errno == EINTR) {
        continue;
      }
      exit(FAILURE);
    }
    if (count == 0) {
      return 0;
    }
    append(into, chunk, (size_t)count);
    return 1;
  }
}

/* The value of header `name` (with its colon) in `head`, or NULL. */
static const char *header_value(const char *head, const char *name) {
  size_t length = strlen(name);
  for (const char *line = strstr(head, "\r\n"); line; line = strstr(line, "\r\n")) {
    line += 2;
    if (strncasecmp(line, name, length) == 0) {
      const char *value = line + length;
      while (*value == ' ' || *value == '\t') {
        value++;
      }
      return value;
    }
  }
  return NULL;
}

int main(int argc, char **argv) {
  signal(SIGPIPE, SIG_IGN);

  struct buffer body = {0};
  append(&body, "", 0);
  for (int index = 1; index < argc; index++) {
    append_field(&body, "arg", argv[index], strlen(argv[index]));
  }
  if (argc > 1 && strcmp(argv[1], "start") == 0) {
    struct buffer input = {0};
    append(&input, "", 0);
    while (read_some(STDIN_FILENO, &input)) {
    }
    /* Like curl, send no `stdin` field for empty input. */
    if (input.size) {
      append_field(&body, "stdin", input.data, input.size);
    }
  }

  int connection = socket(AF_INET, SOCK_STREAM, 0);
  if (connection < 0) {
    return FAILURE;
  }
  struct sockaddr_in address;
  memset(&address, 0, sizeof address);
  address.sin_family = AF_INET;
  address.sin_port = htons(FAKE_DOCKER_PORT);
  address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  while (connect(connection, (struct sockaddr *)&address, sizeof address) != 0) {
    if (errno != EINTR) {
      return FAILURE;
    }
  }

  char head[256];
  int head_size = snprintf(head, sizeof head,
                           "POST / HTTP/1.1\r\n"
                           "Host: 127.0.0.1:%d\r\n"
                           "Content-Type: application/x-www-form-urlencoded\r\n"
                           "Content-Length: %zu\r\n"
                           "Connection: close\r\n"
                           "\r\n",
                           FAKE_DOCKER_PORT, body.size);
  if (head_size < 0 || (size_t)head_size >= sizeof head) {
    return FAILURE;
  }
  write_all(connection, head, (size_t)head_size);
  write_all(connection, body.data, body.size);

  /* The reply must carry Content-Length; a chunked body is refused. */
  struct buffer reply = {0};
  append(&reply, "", 0);
  const char *separator = NULL;
  while (!(separator = strstr(reply.data, "\r\n\r\n"))) {
    if (!read_some(connection, &reply)) {
      return FAILURE;
    }
  }
  size_t head_end = (size_t)(separator - reply.data) + 4;
  reply.data[head_end - 2] = '\0';
  int status = 0;
  if (sscanf(reply.data, "HTTP/1.%*d %d", &status) != 1 || status < 400 ||
      status > 499) {
    return FAILURE;
  }
  const char *declared = header_value(reply.data, "Content-Length:");
  if (!declared || header_value(reply.data, "Transfer-Encoding:")) {
    return FAILURE;
  }
  char *end = NULL;
  errno = 0;
  unsigned long long length = strtoull(declared, &end, 10);
  if (errno || end == declared) {
    return FAILURE;
  }
  while (reply.size - head_end < length) {
    if (!read_some(connection, &reply)) {
      return FAILURE;
    }
  }
  write_all(STDOUT_FILENO, reply.data + head_end, (size_t)length);
  return status - 400;
}
