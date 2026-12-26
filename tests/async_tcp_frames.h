/* Included by async_tcp.c. The send wrapper allows only two bytes per call. */
static void stop_frame(OpalTcpHandle *listener, const char *address, int writing) {
    int client = dial(address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *task;
    if (writing) {
        OpalBytes *body = opal_bytes_try_storage(1, 1);
        *body->data = 'x';
        task = opal_std_tcp_write_frame(peer, body, 1);
        opal_rc_dec(body);
    } else {
        assert(write(client, "\0\0", 2) == 2);
        task = opal_std_tcp_read_frame(peer, 1);
    }
    opal_running_queue = &queue;
    opal_async_schedule(&queue, task);
    opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(task) == OPAL_ASYNC_YIELD);
    assert(((OpalTcpOperation *)opal_async_frame(task))->prefix_used == 2);
    opal_current_task = NULL;
    opal_async_schedule(&queue, task);
    fail_close_fd = peer->fd;
    opal_async_request_stop(task);
    opal_async_drain(&queue);
    assert(task->cancelled && !peer->active && peer->fd == -1);
    opal_async_release(task);
    opal_running_queue = NULL;
    assert(fail_close_fd == -1);
    const char *failure = opal_std_tcp_close(peer);
    assert(failure && !strcmp(failure, "TcpCloseError"));
    assert(!opal_std_tcp_close(peer));
    opal_rc_dec(peer);
    close(client);
}

static void framed_exchange(OpalTcpHandle *listener, const char *address) {
    stop_frame(listener, address, 0);
    stop_frame(listener, address, 1);
    int client = dial(address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    complete(opal_std_tcp_read_frame(peer, 0), "InvalidTcpFrameSizeError");
    complete(opal_std_tcp_read_frame(peer, 65537), "InvalidTcpFrameSizeError");
    const char wire[] = "\0\0\0\3a\0b\0\0\0\1z";
    assert(write(client, wire, sizeof(wire)-1) == sizeof(wire)-1);
    assert(!shutdown(client, SHUT_WR));
    OpalBytes *body = complete(opal_std_tcp_read_frame(peer, 3), NULL);
    assert(body->length == 3 && !memcmp(body->data, "a\0b", 3));
    complete(opal_std_tcp_write_frame(peer, body, 2), "InvalidTcpFrameSizeError");
    opal_async_drop_cold(opal_std_tcp_write_frame(peer, body, 3));
    complete(opal_std_tcp_write_frame(peer, body, 3), NULL);
    char reply[7];
    assert(recv(client, reply, 7, MSG_WAITALL) == 7 && !memcmp(wire, reply, 7));
    opal_rc_dec(body);
    body = complete(opal_std_tcp_read_frame(peer, 1), NULL);
    assert(body->length == 1 && *body->data == 'z');
    opal_rc_dec(body);
    body = complete(opal_std_tcp_read_frame(peer, 1), NULL);
    assert(!body->length);
    complete(opal_std_tcp_write_frame(peer, body, 1), "InvalidTcpFrameSizeError");
    opal_rc_dec(body);
    opal_rc_dec(peer);
    close(client);
    for (size_t length = 1; length < 7; length++) {
        client = dial(address);
        peer = complete(opal_std_tcp_accept(listener), NULL);
        assert(write(client, wire, length) == (ssize_t)length);
        assert(!shutdown(client, SHUT_WR));
        complete(opal_std_tcp_read_frame(peer, 3), "TcpTruncatedFrameError");
        assert(peer->fd == -1);
        opal_rc_dec(peer);
        close(client);
    }
    const uint32_t invalid[] = {0, 4, UINT32_MAX};
    for (size_t i = 0; i < sizeof(invalid)/sizeof(*invalid); i++) {
        client = dial(address);
        peer = complete(opal_std_tcp_accept(listener), NULL);
        uint32_t word = htonl(invalid[i]);
        assert(write(client, &word, 4) == 4);
        complete(opal_std_tcp_read_frame(peer, 3), "InvalidTcpFrameSizeError");
        assert(peer->fd == -1);
        opal_rc_dec(peer);
        close(client);
    }
    sends = 0;
}
