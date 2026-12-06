#pragma once
#include <Arduino.h>

// A copy of your Liked Songs, kept on the knob.
//
// Spotify lists many recordings more than once, under different track IDs,
// and often plays a different one from the one you liked. Its "is this
// liked?" call only knows the ID you liked, so it says no for the other. Each
// copy has the same ISRC (the recording's own code), so the knob keeps the
// list itself and matches on that.
//
// Only the Spotify task may use these.

#define TRACK_ID_LEN 22
#define ISRC_LEN     12

struct LikedSong {
    char id[TRACK_ID_LEN + 1];
    char isrc[ISRC_LEN + 1];   // as liked_isrc() writes it; "" if Spotify has none
};

struct LikedList {
    LikedSong *songs;
    int count, capacity;
    int total;                       // how many Spotify says there are
    char newest[TRACK_ID_LEN + 1];   // the most recently liked, to notice changes
};

// Writes an ISRC as letters and digits only, in upper case. out holds ISRC_LEN + 1.
void liked_isrc(const char *in, char *out);

// Adds a song unless its ID is already there. Returns false when out of room.
bool liked_add(LikedList &list, const char *id, const char *isrc);
// Finds a song by ID or, failing that, by ISRC. Pass a null isrc to match the ID only.
const LikedSong *liked_find(const LikedList &list, const char *id, const char *isrc);
// Removes every song with this ID or ISRC. Returns how many there were.
int liked_remove(LikedList &list, const char *id, const char *isrc);
void liked_free(LikedList &list);

// The list is kept in flash, so a restart doesn't have to download it again.
bool liked_load(LikedList &list);
bool liked_save(const LikedList &list);
