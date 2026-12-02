/* Identify only this process's mapped main executable. Its launch path can
 * already name another inode by the time Darwin schedules main(). */
#include <libproc.h>
#include <mach-o/dyld.h>
#include <stdint.h>
#include <unistd.h>

int bothq_loaded_executable(uint64_t *device, uint64_t *inode) {
    struct proc_regionwithpathinfo region = {0};
    uintptr_t header = (uintptr_t)_dyld_get_image_header(0);
    int bytes = proc_pidinfo(getpid(), PROC_PIDREGIONPATHINFO, header,
                             &region, sizeof(region));
    if (bytes != sizeof(region) || header < region.prp_prinfo.pri_address ||
        header - region.prp_prinfo.pri_address >= region.prp_prinfo.pri_size ||
        region.prp_vip.vip_vi.vi_stat.vst_ino == 0) return 0;
    *device = region.prp_vip.vip_vi.vi_stat.vst_dev;
    *inode = region.prp_vip.vip_vi.vi_stat.vst_ino;
    return 1;
}
