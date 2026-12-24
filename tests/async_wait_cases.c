/* Identical scheduler profile, separate object to avoid symbol collisions. */
#define main test_group_deadline
#include "async_group_deadline.c"
#undef main

#define main test_group_stop
#define dispose stop_dispose
#include "async_group_stop.c"
#undef dispose
#undef main

#define main test_join
#define dispose join_dispose
#include "async_join.c"
#undef dispose
#undef main

#define main test_channel_wait
#define drop wait_drop
#include "async_channel_wait.c"
#undef drop
#undef main

#define main test_reply
#define sender reply_sender
#define receiver reply_receiver
#define drops reply_drops
#include "async_reply.c"
#undef drops
#undef receiver
#undef sender
#undef main
