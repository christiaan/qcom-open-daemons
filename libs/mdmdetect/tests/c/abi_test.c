/* SPDX-License-Identifier: Apache-2.0 */
/*
 * Calls libmdmdetect.so through its C ABI, the way the vendor callers do:
 * memset the struct, call, check the return value and the fields.
 *
 * Usage: abi_test <doha-like root> <empty root> <missing root>
 * Exit status 0 when every check passes.
 */
#include <stddef.h>
#include <stdio.h>
#include <string.h>

#include "mdm_detect.h"

_Static_assert(sizeof(struct mdm_info) == 900, "mdm_info size");
_Static_assert(offsetof(struct mdm_info, name) == 4, "name");
_Static_assert(offsetof(struct mdm_info, link) == 36, "link");
_Static_assert(offsetof(struct mdm_info, powerup_node) == 68, "powerup_node");
_Static_assert(offsetof(struct mdm_info, drv_port) == 323, "drv_port");
_Static_assert(offsetof(struct mdm_info, ramdump_path) == 578, "ramdump_path");
_Static_assert(offsetof(struct mdm_info, esoc_node) == 833, "esoc_node");
_Static_assert(offsetof(struct mdm_info, extra_link_info) == 865, "extra_link_info");
_Static_assert(sizeof(struct dev_info) == 10808, "dev_info size");
_Static_assert(offsetof(struct dev_info, mdm_list) == 8, "mdm_list");
_Static_assert(offsetof(struct dev_info, extra_list) == 3608, "extra_list");

static int failures;

#define CHECK(cond)                                                        \
    do {                                                                   \
        if (!(cond)) {                                                     \
            fprintf(stderr, "%s:%d: check failed: %s\n", __FILE__,        \
                    __LINE__, #cond);                                      \
            failures++;                                                    \
        }                                                                  \
    } while (0)

int main(int argc, char **argv)
{
    struct dev_info info;
    static const char zero[MAX_NAME_LEN];

    if (argc != 4) {
        fprintf(stderr, "usage: %s <doha root> <empty root> <missing root>\n", argv[0]);
        return 2;
    }

    CHECK(get_system_info(NULL) == 1);

    /* doha on 4.14: one internal modem. */
    memset(&info, 0, sizeof(info));
    CHECK(mdmdetect_get_system_info_at(argv[1], &info) == 0);
    CHECK(info.num_modems == 1);
    CHECK(info.num_additional == 0);
    CHECK(info.mdm_list[0].type == MDM_TYPE_INTERNAL);
    CHECK(info.mdm_list[0].type != MDM_TYPE_EXTERNAL);
    CHECK(strcmp(info.mdm_list[0].name, "modem") == 0);
    CHECK(strcmp(info.mdm_list[0].link, "SMD") == 0);
    CHECK(strcmp(info.mdm_list[0].powerup_node, "/dev/subsys_modem") == 0);
    CHECK(strcmp(info.mdm_list[0].drv_port, "N/A") == 0);
    CHECK(strcmp(info.mdm_list[0].ramdump_path, "/data/vendor/tombstones/modem") == 0);
    CHECK(strcmp(info.mdm_list[0].esoc_node, "N/A") == 0);
    CHECK(memcmp(info.mdm_list[0].extra_link_info, zero, sizeof(zero)) == 0);
    CHECK(info.mdm_list[1].type == 0 && info.mdm_list[1].name[0] == 0);

    /* Empty subsystem bus: success, nothing found. */
    memset(&info, 0, sizeof(info));
    CHECK(mdmdetect_get_system_info_at(argv[2], &info) == 0);
    CHECK(info.num_modems == 0 && info.num_additional == 0);

    /* No subsystem bus (mainline): failure, counters zeroed. */
    memset(&info, 0xff, sizeof(info));
    CHECK(mdmdetect_get_system_info_at(argv[3], &info) == 1);
    CHECK(info.num_modems == 0 && info.num_additional == 0);

    if (failures)
        fprintf(stderr, "%d check(s) failed\n", failures);
    else
        printf("abi_test: all checks passed\n");
    return failures ? 1 : 0;
}
