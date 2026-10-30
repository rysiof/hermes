/* QEMU q35; PVH loads the image above 1 MiB */
MEMORY
{
    RAM (rwx) : ORIGIN = 0x00100000, LENGTH = 62M
}
REGION_ALIAS("ROM", RAM);
