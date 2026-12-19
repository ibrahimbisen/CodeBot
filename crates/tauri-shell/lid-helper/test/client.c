#include <stdio.h>
#include <stdlib.h>
#include <xpc/xpc.h>

int main(int argc, char **argv) {
  if (argc != 2) return 2;
  xpc_connection_t helper = xpc_connection_create_mach_service("app.codebot.test.lid", NULL, 0);
  xpc_connection_set_event_handler(helper, ^(xpc_object_t event) { (void)event; });
  xpc_connection_resume(helper);
  xpc_object_t message = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_uint64(message, "request", strtoull(argv[1], NULL, 10));
  xpc_connection_send_message_with_reply(helper, message, NULL, ^(xpc_object_t reply) {
    bool done = xpc_get_type(reply) == XPC_TYPE_DICTIONARY && xpc_dictionary_get_bool(reply, "done");
    printf("%s\n", done ? "done" : "refused");
    exit(done ? 0 : 1);
  });
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
    printf("no answer\n");
    exit(1);
  });
  dispatch_main();
}
