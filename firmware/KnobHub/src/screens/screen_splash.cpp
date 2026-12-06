// Boot animation: the ring sweeps round in each app's colour while the name
// rises into place, then it all fades out into the first screen.
#include "screens.h"
#include "../ui/gfx.h"
#include <Fonts/FreeSansBold24pt7b.h>

#define SWEEP_MS   700
#define TITLE_FROM 250
#define TITLE_MS   450
#define FADE_FROM  1300

static float ease_out(float x)
{
    x = constrain(x, 0.0f, 1.0f);
    return 1 - (1 - x) * (1 - x);
}

float splash_sweep(uint32_t t) { return ease_out(t / (float)SWEEP_MS); }

void splash_render(uint32_t t)
{
    // 256 = fully shown. Everything fades out together at the end.
    int fade = t < FADE_FROM ? 256 : max(0, 256 - (int)(t - FADE_FROM) * 256 / (SPLASH_MS - FADE_FROM));
    uint16_t colors[HOME_APP_COUNT];
    for (int i = 0; i < HOME_APP_COUNT; i++) colors[i] = scale565(home_app_color(HOME_APPS[i]), fade);

    canvas->fillScreen(COL_BG);
    draw_ring_segments(splash_sweep(t), colors, HOME_APP_COUNT);

    float k = ease_out(((int)t - TITLE_FROM) / (float)TITLE_MS);
    int rise = (int)((1 - k) * 14);
    draw_centered("KnobHub", &FreeSansBold24pt7b, 196 + rise, scale565(COL_TEXT, (int)(k * fade)), 280);
}
