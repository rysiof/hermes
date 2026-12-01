/* poll, select and getaddrinfo against Linux and dnsmasq: tools/net_peer/posix_peer.py, on a tap device in a
 * namespace of the run's own, has Python's TCP and UDP echo servers on 192.0.2.1 and 2001:db8::1, one that
 * answers a second and a half late, a closed port, a client that connects in to this image, and dnsmasq as
 * the DNS server for names in .test. */
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <hermes/test.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <string.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define ECHO 7100
#define UDP_ECHO 7101
#define LATE 7102
#define CLOSED 7103
#define IN 7200

static long long millis(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (long long)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static struct sockaddr_in peer(int port) {
    struct sockaddr_in to = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, "192.0.2.1", &to.sin_addr);
    return to;
}

static int connected(int port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    CHECK(fd >= 0);
    struct sockaddr_in to = peer(port);
    CHECK_EQ(connect(fd, (struct sockaddr *)&to, sizeof(to)), 0);
    return fd;
}

static void numeric_addresses_and_ports_and_what_is_refused(void) {
    struct addrinfo hints = {.ai_socktype = SOCK_STREAM};
    struct addrinfo *found = NULL;
    CHECK_EQ(getaddrinfo("192.0.2.1", "7100", &hints, &found), 0);
    CHECK(found != NULL);
    CHECK_EQ(found->ai_family, AF_INET);
    CHECK_EQ(found->ai_socktype, SOCK_STREAM);
    CHECK_EQ(found->ai_protocol, IPPROTO_TCP);
    CHECK_EQ(found->ai_addrlen, sizeof(struct sockaddr_in));
    struct sockaddr_in *in = (struct sockaddr_in *)found->ai_addr;
    CHECK_EQ(ntohs(in->sin_port), 7100);
    CHECK_EQ(ntohl(in->sin_addr.s_addr), 0xc0000201);
    CHECK(found->ai_next == NULL);
    freeaddrinfo(found);

    /* No hints: a stream and a datagram socket's worth. */
    CHECK_EQ(getaddrinfo("2001:db8::1", "53", NULL, &found), 0);
    CHECK_EQ(found->ai_family, AF_INET6);
    CHECK_EQ(found->ai_socktype, SOCK_STREAM);
    CHECK(found->ai_next != NULL);
    CHECK_EQ(found->ai_next->ai_socktype, SOCK_DGRAM);
    CHECK_EQ(found->ai_next->ai_protocol, IPPROTO_UDP);
    CHECK(found->ai_next->ai_next == NULL);
    struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)found->ai_addr;
    CHECK_EQ(ntohs(in6->sin6_port), 53);
    CHECK_EQ(in6->sin6_addr.s6_addr[15], 1);
    freeaddrinfo(found);

    /* No host: the wildcard to listen on, or loopback to connect to. */
    struct addrinfo passive = {.ai_flags = AI_PASSIVE, .ai_family = AF_INET6, .ai_socktype = SOCK_DGRAM};
    CHECK_EQ(getaddrinfo(NULL, "9", &passive, &found), 0);
    CHECK_EQ(memcmp(&((struct sockaddr_in6 *)found->ai_addr)->sin6_addr, &in6addr_any, 16), 0);
    freeaddrinfo(found);
    struct addrinfo local = {.ai_socktype = SOCK_STREAM};
    CHECK_EQ(getaddrinfo(NULL, "9", &local, &found), 0);
    CHECK_EQ(found->ai_family, AF_INET);
    CHECK_EQ(ntohl(((struct sockaddr_in *)found->ai_addr)->sin_addr.s_addr), INADDR_LOOPBACK);
    CHECK_EQ(found->ai_next->ai_family, AF_INET6);
    freeaddrinfo(found);

    struct addrinfo v4 = {.ai_family = AF_INET};
    CHECK_EQ(getaddrinfo("2001:db8::1", "1", &v4, &found), EAI_ADDRFAMILY);
    CHECK_EQ(getaddrinfo("192.0.2.1", "http", &hints, &found), EAI_SERVICE);
    struct addrinfo numeric = {.ai_flags = AI_NUMERICHOST};
    CHECK_EQ(getaddrinfo("peer.test", "1", &numeric, &found), EAI_NONAME);
    CHECK_EQ(getaddrinfo(NULL, NULL, &hints, &found), EAI_NONAME);
    struct addrinfo family = {.ai_family = 99};
    CHECK_EQ(getaddrinfo("192.0.2.1", "1", &family, &found), EAI_FAMILY);
    struct addrinfo kind = {.ai_socktype = 99};
    CHECK_EQ(getaddrinfo("192.0.2.1", "1", &kind, &found), EAI_SOCKTYPE);
    CHECK_STR(gai_strerror(EAI_NONAME), "Name or service not known");
}

static void names_come_from_dnsmasq(void) {
    struct addrinfo hints = {.ai_flags = AI_CANONNAME, .ai_socktype = SOCK_STREAM};
    struct addrinfo *found = NULL;
    CHECK_EQ(getaddrinfo("peer.test", "7100", &hints, &found), 0);
    CHECK_STR(found->ai_canonname, "peer.test");
    CHECK_EQ(found->ai_family, AF_INET);
    CHECK_EQ(ntohl(((struct sockaddr_in *)found->ai_addr)->sin_addr.s_addr), 0xc0000201);
    CHECK(found->ai_next != NULL);
    CHECK_EQ(found->ai_next->ai_family, AF_INET6);
    char text[INET6_ADDRSTRLEN];
    CHECK_STR(inet_ntop(AF_INET6, &((struct sockaddr_in6 *)found->ai_next->ai_addr)->sin6_addr, text, sizeof(text)),
              "2001:db8::1");
    /* And what it found is where the echo server is, by both versions. */
    for (struct addrinfo *each = found; each != NULL; each = each->ai_next) {
        int fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
        CHECK(fd >= 0);
        CHECK_EQ(connect(fd, each->ai_addr, each->ai_addrlen), 0);
        CHECK_EQ(send(fd, "named", 5, 0), 5);
        char back[8] = {0};
        CHECK_EQ(recv(fd, back, 5, MSG_WAITALL), 5);
        CHECK_STR(back, "named");
        close(fd);
    }
    freeaddrinfo(found);

    struct addrinfo six = {.ai_family = AF_INET6};
    CHECK_EQ(getaddrinfo("v4only.test", NULL, &six, &found), EAI_NONAME);
    CHECK_EQ(getaddrinfo("nobody.test", NULL, NULL, &found), EAI_NONAME);
}

static void poll_waits_for_data_and_says_when_time_ran_out(void) {
    int fd = connected(ECHO);
    struct pollfd one = {.fd = fd, .events = POLLIN | POLLOUT};
    CHECK_EQ(poll(&one, 1, 1000), 1);
    CHECK_EQ(one.revents, POLLOUT);
    one.events = POLLIN;
    long long before = millis();
    CHECK_EQ(poll(&one, 1, 300), 0);
    long long waited = millis() - before;
    CHECK(waited >= 300);
    CHECK(waited < 5000);
    CHECK_EQ(one.revents, 0);
    CHECK_EQ(send(fd, "ping", 4, 0), 4);
    CHECK_EQ(poll(&one, 1, 5000), 1);
    CHECK_EQ(one.revents, POLLIN);
    char back[8] = {0};
    CHECK_EQ(recv(fd, back, sizeof(back), 0), 4);
    CHECK_STR(back, "ping");

    /* One that answers late: nothing for a while, then something, without a busy wait being needed. */
    int late = connected(LATE);
    struct pollfd two[3] = {
        {.fd = late, .events = POLLIN},
        {.fd = fd, .events = POLLIN},
        {.fd = -1, .events = POLLIN},
    };
    before = millis();
    CHECK_EQ(poll(two, 3, 10000), 1);
    CHECK(millis() - before >= 1000);
    CHECK_EQ(two[0].revents, POLLIN);
    CHECK_EQ(two[1].revents, 0);
    CHECK_EQ(two[2].revents, 0);
    CHECK_EQ(recv(late, back, sizeof(back), 0), 4);
    /* It then closes: readable, for the end of the stream. */
    CHECK_EQ(poll(two, 1, 5000), 1);
    CHECK_EQ(recv(late, back, sizeof(back), 0), 0);
    close(late);

    /* A descriptor that isn't open, and the console's output. */
    struct pollfd odd[2] = {{.fd = 63, .events = POLLIN}, {.fd = 1, .events = POLLOUT}};
    CHECK_EQ(poll(odd, 2, 0), 2);
    CHECK_EQ(odd[0].revents, POLLNVAL);
    CHECK_EQ(odd[1].revents, POLLOUT);
    close(fd);
}

static void a_nonblocking_connect_finishes_by_poll_and_says_why_by_so_error(void) {
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    struct sockaddr_in to = peer(ECHO);
    CHECK_EQ(connect(fd, (struct sockaddr *)&to, sizeof(to)), -1);
    CHECK_EQ(errno, EINPROGRESS);
    CHECK_EQ(connect(fd, (struct sockaddr *)&to, sizeof(to)), -1);
    CHECK(errno == EALREADY || errno == EISCONN);
    struct pollfd one = {.fd = fd, .events = POLLOUT};
    CHECK_EQ(poll(&one, 1, 5000), 1);
    CHECK_EQ(one.revents, POLLOUT);
    int error = -1;
    socklen_t length = sizeof(error);
    CHECK_EQ(getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length), 0);
    CHECK_EQ(error, 0);
    close(fd);

    fd = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
    to = peer(CLOSED);
    CHECK_EQ(connect(fd, (struct sockaddr *)&to, sizeof(to)), -1);
    CHECK_EQ(errno, EINPROGRESS);
    one.revents = 0;
    CHECK_EQ(poll(&one, 1, 5000), 1);
    CHECK(one.revents & POLLERR);
    CHECK_EQ(getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &length), 0);
    CHECK_EQ(error, ECONNREFUSED);
    close(fd);
}

static void select_says_which_of_several(void) {
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in any = {.sin_family = AF_INET};
    CHECK_EQ(bind(udp, (struct sockaddr *)&any, sizeof(any)), 0);
    int late = connected(LATE);
    fd_set read;
    FD_ZERO(&read);
    FD_SET(udp, &read);
    FD_SET(late, &read);
    int top = (udp > late ? udp : late) + 1;
    struct timeval none = {0, 0};
    CHECK_EQ(select(top, &read, NULL, NULL, &none), 0);
    CHECK(!FD_ISSET(udp, &read));

    /* A connected stream can be written to at once, whatever's to be read. */
    fd_set write;
    FD_ZERO(&write);
    FD_SET(late, &write);
    FD_ZERO(&read);
    FD_SET(udp, &read);
    struct timeval wait = {5, 0};
    CHECK_EQ(select(top, &read, &write, NULL, &wait), 1);
    CHECK(!FD_ISSET(udp, &read));
    CHECK(FD_ISSET(late, &write));

    /* The datagram's echo is back long before the late one has anything. */
    struct sockaddr_in echo = peer(UDP_ECHO);
    CHECK_EQ(sendto(udp, "dgram", 5, 0, (struct sockaddr *)&echo, sizeof(echo)), 5);
    FD_ZERO(&read);
    FD_SET(udp, &read);
    FD_SET(late, &read);
    wait.tv_sec = 5;
    CHECK_EQ(select(top, &read, NULL, NULL, &wait), 1);
    CHECK(FD_ISSET(udp, &read));
    CHECK(!FD_ISSET(late, &read));
    char back[8] = {0};
    CHECK_EQ(recv(udp, back, sizeof(back), 0), 5);
    CHECK_STR(back, "dgram");

    FD_ZERO(&read);
    FD_SET(late, &read);
    struct timeval long_wait = {10, 0};
    CHECK_EQ(select(late + 1, &read, NULL, NULL, &long_wait), 1);
    CHECK(FD_ISSET(late, &read));

    FD_ZERO(&read);
    FD_SET(63, &read);
    CHECK_EQ(select(64, &read, NULL, NULL, &none), -1);
    CHECK_EQ(errno, EBADF);
    struct timeval bad = {0, 1000000};
    CHECK_EQ(select(1, NULL, NULL, NULL, &bad), -1);
    CHECK_EQ(errno, EINVAL);
    close(udp);
    close(late);
}

static void a_listener_is_readable_when_linux_connects_in(void) {
    int listener = socket(AF_INET6, SOCK_STREAM, 0);
    struct sockaddr_in6 any = {.sin6_family = AF_INET6, .sin6_port = htons(IN)};
    CHECK_EQ(bind(listener, (struct sockaddr *)&any, sizeof(any)), 0);
    CHECK_EQ(listen(listener, 1), 0);
    /* The peer keeps trying, to 2001:db8::2. */
    struct pollfd one = {.fd = listener, .events = POLLIN};
    CHECK_EQ(poll(&one, 1, 60000), 1);
    CHECK_EQ(one.revents, POLLIN);
    int fd = accept(listener, NULL, NULL);
    CHECK(fd >= 0);
    char text[8] = {0};
    CHECK_EQ(recv(fd, text, 2, MSG_WAITALL), 2);
    CHECK_STR(text, "in");
    close(fd);
    close(listener);
    /* Done: the peer can check dnsmasq's log and go. */
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in bye = peer(7199);
    CHECK_EQ(sendto(udp, "bye", 3, 0, (struct sockaddr *)&bye, sizeof(bye)), 3);
    usleep(200000);
    close(udp);
}

static const struct hermes_test_case cases[] = {
    HERMES_CASE(numeric_addresses_and_ports_and_what_is_refused),
    HERMES_CASE(names_come_from_dnsmasq),
    HERMES_CASE(poll_waits_for_data_and_says_when_time_ran_out),
    HERMES_CASE(a_nonblocking_connect_finishes_by_poll_and_says_why_by_so_error),
    HERMES_CASE(select_says_which_of_several),
    HERMES_CASE(a_listener_is_readable_when_linux_connects_in),
};

int main(void) { return hermes_test_run("c_net", cases, HERMES_CASES(cases)); }
