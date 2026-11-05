/* BSD sockets on the kernel's network stack, over loopback: a TCP echo server on its own thread for IPv4
 * and IPv6, UDP datagrams both ways, the addresses each end sees, and what's refused. Both ends are this
 * image's, so this says these calls agree with the kernel's sockets, not with another stack's. */
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <hermes/test.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

static int listener;

static void *echo_one(void *arg) {
    (void)arg;
    struct sockaddr_storage peer;
    socklen_t length = sizeof(peer);
    int fd = accept(listener, (struct sockaddr *)&peer, &length);
    if (fd < 0) {
        return (void *)(long)errno;
    }
    char buffer[64];
    ssize_t n;
    while ((n = recv(fd, buffer, sizeof(buffer), 0)) > 0) {
        send(fd, buffer, (size_t)n, 0);
    }
    close(fd);
    return NULL;
}

static void echo_over(int family, const char *text_address) {
    listener = socket(family, SOCK_STREAM, 0);
    CHECK(listener >= 0);
    int on = 1;
    CHECK_EQ(setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on)), 0);
    struct sockaddr_storage address = {0};
    socklen_t length;
    if (family == AF_INET) {
        struct sockaddr_in *in = (struct sockaddr_in *)&address;
        in->sin_family = AF_INET;
        in->sin_port = htons(7070);
        CHECK_EQ(inet_pton(AF_INET, text_address, &in->sin_addr), 1);
        length = sizeof(*in);
    } else {
        struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)&address;
        in6->sin6_family = AF_INET6;
        in6->sin6_port = htons(7070);
        CHECK_EQ(inet_pton(AF_INET6, text_address, &in6->sin6_addr), 1);
        length = sizeof(*in6);
    }
    CHECK_EQ(bind(listener, (struct sockaddr *)&address, length), 0);
    CHECK_EQ(listen(listener, 2), 0);
    pthread_t server;
    CHECK_EQ(pthread_create(&server, NULL, echo_one, NULL), 0);

    int client = socket(family, SOCK_STREAM, IPPROTO_TCP);
    CHECK(client >= 0);
    CHECK_EQ(setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on)), 0);
    CHECK_EQ(connect(client, (struct sockaddr *)&address, length), 0);
    CHECK_EQ(connect(client, (struct sockaddr *)&address, length), -1);
    CHECK_EQ(errno, EISCONN);
    struct sockaddr_storage seen;
    socklen_t seen_length = sizeof(seen);
    CHECK_EQ(getpeername(client, (struct sockaddr *)&seen, &seen_length), 0);
    CHECK_EQ(seen.ss_family, family);
    CHECK_EQ(ntohs(((struct sockaddr_in *)&seen)->sin_port), 7070);
    const char *messages[] = {"first", "second, longer", "third"};
    for (int i = 0; i < 3; i++) {
        size_t n = strlen(messages[i]);
        CHECK_EQ(send(client, messages[i], n, 0), (ssize_t)n);
        char back[64] = {0};
        CHECK_EQ(recv(client, back, n, MSG_WAITALL), (ssize_t)n);
        CHECK_STR(back, messages[i]);
    }
    /* read and write are the same calls, on the same descriptor. */
    CHECK_EQ(write(client, "rw", 2), 2);
    char rw[3] = {0};
    CHECK_EQ(read(client, rw, 2), 2);
    CHECK_STR(rw, "rw");
    CHECK_EQ(shutdown(client, SHUT_WR), 0);
    char nothing;
    CHECK_EQ(recv(client, &nothing, 1, 0), 0);
    void *result;
    CHECK_EQ(pthread_join(server, &result), 0);
    CHECK(result == NULL);
    CHECK_EQ(close(client), 0);
    CHECK_EQ(close(listener), 0);
}

static void tcp_echo_over_ipv4(void) { echo_over(AF_INET, "127.0.0.1"); }
static void tcp_echo_over_ipv6(void) { echo_over(AF_INET6, "::1"); }

static void udp_datagrams_both_ways(void) {
    int server = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(server >= 0);
    struct sockaddr_in address = {.sin_family = AF_INET, .sin_port = htons(7071)};
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    CHECK_EQ(bind(server, (struct sockaddr *)&address, sizeof(address)), 0);
    int client = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(client >= 0);
    /* Never bound: the first sendto gives it a port. */
    CHECK_EQ(sendto(client, "ping", 4, 0, (struct sockaddr *)&address, sizeof(address)), 4);
    char buffer[16] = {0};
    struct sockaddr_in from;
    socklen_t from_length = sizeof(from);
    CHECK_EQ(recvfrom(server, buffer, sizeof(buffer), 0, (struct sockaddr *)&from, &from_length), 4);
    CHECK_STR(buffer, "ping");
    CHECK_EQ(from_length, sizeof(struct sockaddr_in));
    CHECK(ntohs(from.sin_port) != 0);
    CHECK_EQ(sendto(server, "pong", 4, 0, (struct sockaddr *)&from, from_length), 4);
    memset(buffer, 0, sizeof(buffer));
    CHECK_EQ(recv(client, buffer, sizeof(buffer), 0), 4);
    CHECK_STR(buffer, "pong");
    struct sockaddr_in mine;
    socklen_t mine_length = sizeof(mine);
    CHECK_EQ(getsockname(client, (struct sockaddr *)&mine, &mine_length), 0);
    CHECK_EQ(mine.sin_port, from.sin_port);
    /* Nothing more is coming: a receive timeout says so. */
    struct timeval wait = {0, 30000};
    CHECK_EQ(setsockopt(server, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof(wait)), 0);
    CHECK_EQ(recv(server, buffer, sizeof(buffer), 0), -1);
    CHECK_EQ(errno, EAGAIN);
    CHECK_EQ(recv(server, buffer, sizeof(buffer), MSG_DONTWAIT), -1);
    CHECK_EQ(errno, EAGAIN);
    close(client);
    close(server);
}

static void what_is_refused(void) {
    CHECK_EQ(socket(AF_UNSPEC, SOCK_STREAM, 0), -1);
    CHECK_EQ(errno, EAFNOSUPPORT);
    CHECK_EQ(socket(AF_INET, 99, 0), -1);
    CHECK_EQ(errno, EINVAL);
    CHECK_EQ(listen(0, 1), -1);
    CHECK_EQ(errno, EBADF);
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in closed = {.sin_family = AF_INET, .sin_port = htons(7999)};
    closed.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    CHECK_EQ(connect(fd, (struct sockaddr *)&closed, sizeof(closed)), -1);
    CHECK_EQ(errno, ECONNREFUSED);
    close(fd);
    /* A nonblocking listener with nobody waiting. */
    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in any = {.sin_family = AF_INET, .sin_port = htons(7072)};
    CHECK_EQ(bind(fd, (struct sockaddr *)&any, sizeof(any)), 0);
    CHECK_EQ(listen(fd, 1), 0);
    CHECK(fcntl(fd, F_GETFL) & O_NONBLOCK);
    CHECK_EQ(accept(fd, NULL, NULL), -1);
    CHECK_EQ(errno, EAGAIN);
    CHECK_EQ(fcntl(fd, F_SETFL, 0), 0);
    CHECK(!(fcntl(fd, F_GETFL) & O_NONBLOCK));
    close(fd);
    char text[INET6_ADDRSTRLEN];
    struct in6_addr six;
    CHECK_EQ(inet_pton(AF_INET6, "2001:db8:0:0:1:0:0:1", &six), 1);
    CHECK_STR(inet_ntop(AF_INET6, &six, text, sizeof(text)), "2001:db8::1:0:0:1");
    CHECK_EQ(inet_pton(AF_INET, "256.1.1.1", &six), 0);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(tcp_echo_over_ipv4),
    HERMES_CASE(tcp_echo_over_ipv6),
    HERMES_CASE(udp_datagrams_both_ways),
    HERMES_CASE(what_is_refused),
};

int main(void) { return hermes_test_run("c_sockets", cases, HERMES_CASES(cases)); }
