#include "liked.h"
#include <FFat.h>

#define LIKED_FILE  "/liked.bin"
#define LIKED_MAGIC 0x3153424B   // "KBS1"
#define LIKED_MAX   50000        // about 1.8 MB of PSRAM

struct FileHeader {
    uint32_t magic;
    int32_t count, total;
    char newest[TRACK_ID_LEN + 1];
};

void liked_isrc(const char *in, char *out)
{
    int n = 0;
    for (; *in && n < ISRC_LEN; in++)
        if (isalnum((unsigned char)*in)) out[n++] = toupper((unsigned char)*in);
    out[n] = 0;
}

static bool reserve(LikedList &list, int capacity)
{
    if (capacity <= list.capacity) return true;
    if (capacity > LIKED_MAX) return false;
    LikedSong *songs = (LikedSong *)ps_realloc(list.songs, capacity * sizeof(LikedSong));
    if (!songs) return false;
    list.songs = songs;
    list.capacity = capacity;
    return true;
}

const LikedSong *liked_find(const LikedList &list, const char *id, const char *isrc)
{
    for (int i = 0; i < list.count; i++)
        if (!strcmp(list.songs[i].id, id)) return &list.songs[i];
    if (!isrc || !*isrc) return nullptr;
    for (int i = 0; i < list.count; i++)
        if (!strcmp(list.songs[i].isrc, isrc)) return &list.songs[i];
    return nullptr;
}

bool liked_add(LikedList &list, const char *id, const char *isrc)
{
    if (!*id || strlen(id) > TRACK_ID_LEN || liked_find(list, id, nullptr)) return true;
    if (list.count == list.capacity &&
        (list.capacity >= LIKED_MAX || !reserve(list, min(LIKED_MAX, max(1024, list.capacity * 2))))) return false;
    LikedSong &song = list.songs[list.count++];
    strlcpy(song.id, id, sizeof(song.id));
    liked_isrc(isrc, song.isrc);
    return true;
}

int liked_remove(LikedList &list, const char *id, const char *isrc)
{
    int kept = 0;
    for (int i = 0; i < list.count; i++) {
        const LikedSong &song = list.songs[i];
        bool match = !strcmp(song.id, id) || (isrc && *isrc && !strcmp(song.isrc, isrc));
        if (!match) list.songs[kept++] = song;
    }
    int removed = list.count - kept;
    list.count = kept;
    return removed;
}

void liked_free(LikedList &list)
{
    free(list.songs);
    list = {};
}

// ---------- Flash ----------

// The sketch's partition scheme has a FAT partition that nothing else uses.
static bool mounted()
{
    static bool tried, ok;
    if (!tried) {
        tried = true;
        ok = FFat.begin(true);   // true: format it the first time
    }
    return ok;
}

bool liked_load(LikedList &list)
{
    if (!mounted() || !FFat.exists(LIKED_FILE)) return false;
    File f = FFat.open(LIKED_FILE, "r");
    if (!f) return false;
    FileHeader h;
    bool ok = f.read((uint8_t *)&h, sizeof(h)) == sizeof(h) && h.magic == LIKED_MAGIC &&
              h.count >= 0 && h.count <= LIKED_MAX &&
              f.size() == sizeof(h) + h.count * sizeof(LikedSong) &&   // all of it was written
              reserve(list, h.count + 256);
    size_t bytes = ok ? h.count * sizeof(LikedSong) : 0;
    ok = ok && f.read((uint8_t *)list.songs, bytes) == bytes;
    f.close();
    if (!ok) return false;
    for (int i = 0; i < h.count; i++) {
        list.songs[i].id[TRACK_ID_LEN] = 0;
        list.songs[i].isrc[ISRC_LEN] = 0;
    }
    list.count = h.count;
    list.total = h.total;
    h.newest[TRACK_ID_LEN] = 0;
    strlcpy(list.newest, h.newest, sizeof(list.newest));
    return true;
}

bool liked_save(const LikedList &list)
{
    if (!mounted()) return false;
    File f = FFat.open(LIKED_FILE, "w");
    if (!f) return false;
    FileHeader h = {};
    h.magic = LIKED_MAGIC;
    h.count = list.count;
    h.total = list.total;
    strlcpy(h.newest, list.newest, sizeof(h.newest));
    size_t bytes = list.count * sizeof(LikedSong);
    bool ok = f.write((const uint8_t *)&h, sizeof(h)) == sizeof(h) &&
              (bytes == 0 || f.write((const uint8_t *)list.songs, bytes) == bytes);
    f.close();
    if (!ok) FFat.remove(LIKED_FILE);
    return ok;
}
