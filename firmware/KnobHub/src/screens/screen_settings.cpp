// Settings, one per page like the mixer: the dial changes the value, the side
// buttons switch settings, tapping the middle flips on/off settings. The last
// page restarts the knob.
#include "screens.h"
#include "../ui/gfx.h"
#include "../services/settings.h"
#include <Fonts/FreeSans9pt7b.h>
#include <Fonts/FreeSansBold12pt7b.h>
#include <Fonts/FreeSansBold24pt7b.h>

void draw_chevron(int cx, bool right);

const uint16_t COL_SETTINGS = rgb(255, 176, 50);
const uint16_t COL_DIMMED   = rgb(110, 110, 110);

static void draw_setting(Setting s)
{
    bool off = setting_is_toggle(s) && setting(s) == 0;
    draw_centered(setting_name(s), &FreeSansBold12pt7b, 132, COL_TEXT, 240);
    char v[16];
    setting_label(s, v, sizeof(v));
    draw_centered(v, &FreeSansBold24pt7b, 200, off ? COL_DIMMED : COL_TEXT, 170);
    draw_centered(setting_hint(s), &FreeSans9pt7b, 232, COL_DIMMED, 200);
}

static void draw_restart(bool armed)
{
    draw_centered("Restart", &FreeSansBold12pt7b, 132, COL_TEXT, 240);
    draw_centered(armed ? "Sure?" : "Tap", &FreeSansBold24pt7b, 200, armed ? COL_SETTINGS : COL_TEXT, 170);
    draw_centered(armed ? "Tap again to restart" : "Reboots the knob", &FreeSans9pt7b, 232, COL_DIMMED, 200);
}

void settings_render(int page, bool gauge, bool restart_armed)
{
    canvas->fillScreen(COL_BG);
    draw_home_button();
    bool restart = page == SETTINGS_PAGE_RESTART;
    if (restart) draw_restart(restart_armed);
    else draw_setting((Setting)page);

    draw_chevron(SIDE_BUTTON_PREV_X, false);
    draw_chevron(SIDE_BUTTON_NEXT_X, true);

    const int dot_y = 272, spacing = 14;
    for (int i = 0; i < SETTINGS_PAGES; i++) {
        int x = CENTER + (2 * i - (SETTINGS_PAGES - 1)) * spacing / 2;
        canvas->fillCircle(x, dot_y, i == page ? 4 : 3, i == page ? COL_TEXT : rgb(80, 80, 80));
    }
    // Last, so it sits on top of everything.
    if (gauge && !restart) draw_outer_ring(setting_fraction((Setting)page), COL_SETTINGS);
}
