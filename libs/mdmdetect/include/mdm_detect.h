/* SPDX-License-Identifier: Apache-2.0 */
/*
 * Open header for libmdmdetect.so: which modems and remote processors the
 * board has.
 *
 * Written from doha-mainline/docs/clean-room/libmdmdetect.md. The layout
 * matches the vendor library's, which existing vendor binaries are built
 * against. struct dev_info, num_modems, mdm_list, type, MDM_TYPE_EXTERNAL,
 * MAX_NAME_LEN and get_system_info are the publicly known names; the other
 * names are ours.
 */
#ifndef MDM_DETECT_H
#define MDM_DETECT_H

#ifdef __cplusplus
extern "C" {
#endif

#define MAX_NAME_LEN 32       /* name, link, esoc_node, extra_link_info */
#define MDM_MAX_PATH_LEN 255  /* powerup_node, drv_port, ramdump_path */
#define MDM_MAX_MODEMS 4
#define MDM_MAX_ADDITIONAL 8

enum mdm_type {
    MDM_TYPE_EXTERNAL = 0,    /* external (eSoC) modem */
    MDM_TYPE_INTERNAL = 1,    /* internal modem subsystem ("modem*") */
    MDM_TYPE_SENSOR_DSP = 2,  /* "slpi", only in extra_list */
    MDM_TYPE_SECURE_PROC = 3, /* "spss", only in extra_list */
};

/* One modem or remote processor; 900 bytes. Strings are NUL-terminated. */
struct mdm_info {
    int type;                             /* enum mdm_type */
    char name[MAX_NAME_LEN];              /* subsystem name, e.g. "modem" */
    char link[MAX_NAME_LEN];              /* "SMD" for internal modems */
    char powerup_node[MDM_MAX_PATH_LEN];  /* "/dev/subsys_<name>" */
    char drv_port[MDM_MAX_PATH_LEN];      /* "N/A" for internal modems */
    char ramdump_path[MDM_MAX_PATH_LEN];  /* "/data/vendor/tombstones/<name>" */
    char esoc_node[MAX_NAME_LEN];         /* "N/A" for internal modems */
    char extra_link_info[MAX_NAME_LEN];   /* not written for internal modems */
};

/* 10808 bytes. */
struct dev_info {
    int num_modems;                       /* entries used in mdm_list */
    int num_additional;                   /* entries used in extra_list */
    struct mdm_info mdm_list[MDM_MAX_MODEMS];
    struct mdm_info extra_list[MDM_MAX_ADDITIONAL];
};

/*
 * Fills *info. Zero the whole struct first: only the two counters and the
 * reported entries are written. Returns 0 on success (also when nothing is
 * found) and 1 on failure: info is NULL, the subsystem bus can't be read
 * (always the case on a mainline kernel), the board has external modems,
 * or there are too many entries. Thread-safe, keeps no state.
 */
int get_system_info(struct dev_info *info);

/*
 * Not in the vendor library: get_system_info() with the sysfs tree looked
 * up under root instead of "/" (NULL means "/"). For tests.
 */
int mdmdetect_get_system_info_at(const char *root, struct dev_info *info);

#ifdef __cplusplus
}
#endif

#endif /* MDM_DETECT_H */
