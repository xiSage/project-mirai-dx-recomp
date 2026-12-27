/* Compile-time hooks. Audio hooks observe the original functions. The optional
 * rhythm-game hooks below also control display waits and animation sampling.
 *
 * Build with: pwsh scripts/build.ps1 -Dll
 */
#include "overrides.h"

static void report(Context *ctx, uint32_t address) {
    if (ctx->host->hook) ctx->host->hook(ctx, address);
}

/* Report frame and song clock events. */
RECOMP_OVERRIDE(0x001077B0) {
    report(ctx, 0x001077B0);
    TAIL_CALL(RECOMP_ORIGINAL(0x001077B0));
}

RECOMP_OVERRIDE(0x003BA454) {
    report(ctx, 0x003BA454);
    TAIL_CALL(RECOMP_ORIGINAL(0x003BA454));
}

/* Pass the scale through r12 and restore the caller register. */
static float frame_scale(Context *ctx, uint32_t address) {
    uint32_t saved = ctx->r[12];
    ctx->r[12] = 0x3f800000u;
    report(ctx, address);
    float scale = vfp_from_s(ctx->r[12]);
    ctx->r[12] = saved;
    return scale;
}

/* Skip only the redundant wait. */
RECOMP_OVERRIDE(0x0010DB80) {
    if (frame_scale(ctx, 0x0010DB80) < 1.0f) RETURN_TO(ctx->r[14]);
    TAIL_CALL(RECOMP_ORIGINAL(0x0010DB80));
}

/* Throttle idle decisions independently of event checks. */
RECOMP_OVERRIDE(0x003DA610) {
    if (ctx->r[14] == 0x0029B4A4 && frame_scale(ctx, 0x003DA610) == 0.0f)
        RETURN_TO(ctx->r[14]);
    TAIL_CALL(RECOMP_ORIGINAL(0x003DA610));
}

/* Interpolate movement without advancing the action queue. */
RECOMP_OVERRIDE(0x0020769C) {
    if (frame_scale(ctx, 0x0020769C) != 0.0f)
        TAIL_CALL(RECOMP_ORIGINAL(0x0020769C));

    uint32_t actor = ctx->r[0];
    if (mem_read8(ctx, actor + 0x694)) RETURN_TO(ctx->r[14]);
    uint32_t queue = actor + ((int32_t)mem_read32(ctx, actor + 0x6e8) > 0 ? 0x6c8 : 0x69c);
    if (!mem_read32(ctx, queue + 0x20)) RETURN_TO(ctx->r[14]);
    uint32_t action = mem_read16(ctx, mem_read32(ctx, queue));
    if (action == 0x2b || action == 0x2c) {
        ctx->r[15] = 0x00207154;
        TAIL_CALL(recomp_call);
    }
    if ((action == 0x29 || action == 0x2a || action == 0xde || action == 0xbf ||
         action == 0xd4 || (action >= 0xaa && action <= 0xac)) &&
        mem_read8(ctx, actor + 0x664)) {
        uint32_t index = mem_read32(ctx, actor + 0x674);
        if (index < 128) {
            uint32_t goal = actor + 0x64 + 12 * index;
            if (vfp_from_s(mem_read32(ctx, actor + 0x40)) != vfp_from_s(mem_read32(ctx, goal)) ||
                vfp_from_s(mem_read32(ctx, actor + 0x48)) != vfp_from_s(mem_read32(ctx, goal + 8))) {
                ctx->r[15] = 0x002072B0;
                TAIL_CALL(recomp_call);
            }
        }
    }
    RETURN_TO(ctx->r[14]);
}

/* Register costume and shop controllers without skipping input or animations. */
RECOMP_OVERRIDE(0x001D9728) {
    report(ctx, 0x001D9728);
    TAIL_CALL(RECOMP_ORIGINAL(0x001D9728));
}

RECOMP_OVERRIDE(0x003D2770) {
    report(ctx, 0x003D2770);
    TAIL_CALL(RECOMP_ORIGINAL(0x003D2770));
}

/* Keep expression changes responsive between ticks. */
RECOMP_OVERRIDE(0x0012A154) {
    if (ctx->r[14] == 0x00110C60 && frame_scale(ctx, 0x0012A154) == 0.0f)
        RETURN_TO(ctx->r[14]);
    TAIL_CALL(RECOMP_ORIGINAL(0x0012A154));
}

/* Advance blend weights and counters together. */
RECOMP_OVERRIDE(0x0011FFBC) {
    if (ctx->r[14] == 0x00110B9C && frame_scale(ctx, 0x0011FFBC) == 0.0f)
        RETURN_TO(ctx->r[14]);
    TAIL_CALL(RECOMP_ORIGINAL(0x0011FFBC));
}

/* Both the gallery and title screen consume movie frames here. Their callers
 * continue processing input and testing for completion on every refresh. */
RECOMP_OVERRIDE(0x00399624) {
    if (frame_scale(ctx, 0x00399624) == 0.0f)
        RETURN_TO(ctx->r[14]);
    TAIL_CALL(RECOMP_ORIGINAL(0x00399624));
}

/* Identify the active title bar before it updates its scroll counter. */
RECOMP_OVERRIDE(0x0039A4A0) {
    report(ctx, 0x0039A4A0);
    TAIL_CALL(RECOMP_ORIGINAL(0x0039A4A0));
}

/* The player also uses the animation increment as a unit scale for its text.
 * Correct only the advancing disc sample, not the shared constant or paused pose. */
RECOMP_OVERRIDE(0x002E7310) {
    if (ctx->r[14] == 0x0039B0A0) {
        float scale = frame_scale(ctx, 0x002E7310);
        if (scale != 1.0f) {
            uint32_t base = ctx->r[11];
            float start = vfp_from_s(mem_read32(ctx, base + 0x8c));
            float end = vfp_from_s(mem_read32(ctx, base + 0x90));
            float sample = vfp_from_s(ctx->vfp[0]) - (1.0f - scale);
            if (sample < start) sample += end - start;
            ctx->vfp[0] = vfp_to_s_in(*ctx->fpscr, sample);
            mem_write32(ctx, base + 0x94, ctx->vfp[0]);
        }
    }
    TAIL_CALL(RECOMP_ORIGINAL(0x002E7310));
}

/* Restore the speed before returning to the scheduler. */
RECOMP_OVERRIDE(0x0032D608) {
    float scale = frame_scale(ctx, 0x0032D608);
    if (scale == 1.0f) TAIL_CALL(RECOMP_ORIGINAL(0x0032D608));
    uint32_t addr = ctx->r[0] + 0x40;
    uint32_t speed = mem_read32(ctx, addr);
    mem_write32(ctx, addr, vfp_to_s_in(*ctx->fpscr, vfp_from_s(speed) * scale));
    uint32_t next = RECOMP_ORIGINAL(0x0032D608)(ctx);
    mem_write32(ctx, addr, speed);
    return next;
}

/* Limit camera interpolation to selected call sites. */
RECOMP_OVERRIDE(0x004166B4) {
    if (ctx->r[14] == 0x0040EA50 || ctx->r[14] == 0x0040EAD4)
        report(ctx, 0x004166B4);
    TAIL_CALL(RECOMP_ORIGINAL(0x004166B4));
}

/* Engine stream start: r1 = voice, r2 = codec, r3 = options. */
RECOMP_OVERRIDE(0x0033F34C) {
    report(ctx, 0x0033F34C);
    TAIL_CALL(RECOMP_ORIGINAL(0x0033F34C));
}

/* Engine stream release: the voice is destroyed here when the title stops a song. */
RECOMP_OVERRIDE(0x0026CCB4) {
    report(ctx, 0x0026CCB4);
    TAIL_CALL(RECOMP_ORIGINAL(0x0026CCB4));
}

/* The engine's voice volume setter: r0 = voice, s0 = the level it computed. The level a
 * sound starts at, every fade step and a pause all pass through here, so the host takes
 * the title's value instead of deriving one from the archive. */
RECOMP_OVERRIDE(0x0026CBE0) {
    report(ctx, 0x0026CBE0);
    TAIL_CALL(RECOMP_ORIGINAL(0x0026CBE0));
}

/* The sound request funnel: r1 = sound id, one path for streams and effects alike. */
RECOMP_OVERRIDE(0x002AD48C) {
    report(ctx, 0x002AD48C);
    TAIL_CALL(RECOMP_ORIGINAL(0x002AD48C));
}

/* The engine's per-frame sound update: it drains each channel's command queue and
 * advances the stream players here, once a frame. */
RECOMP_OVERRIDE(0x0010F2C4) {
    report(ctx, 0x0010F2C4);
    TAIL_CALL(RECOMP_ORIGINAL(0x0010F2C4));
}
/* The sound thread's channel command execution: the engine acts on a queued start,
 * pause, stop or seek here, one frame or more after the title queued it. */
RECOMP_OVERRIDE(0x0015763C) {
    report(ctx, 0x0015763C);
    TAIL_CALL(RECOMP_ORIGINAL(0x0015763C));
}
RECOMP_OVERRIDE(0x001576E0) {
    report(ctx, 0x001576E0);
    TAIL_CALL(RECOMP_ORIGINAL(0x001576E0));
}
/* The engine's sound-player command dispatch: r0 = player object, r1 = out voice,
 * r2 = sound id, r3 = options. The player's vtable decides what happens. */
RECOMP_OVERRIDE(0x002E5840) {
    report(ctx, 0x002E5840);
    TAIL_CALL(RECOMP_ORIGINAL(0x002E5840));
}
RECOMP_OVERRIDE(0x002E58B4) {
    report(ctx, 0x002E58B4);
    TAIL_CALL(RECOMP_ORIGINAL(0x002E58B4));
}
RECOMP_OVERRIDE(0x002E5C38) {
    report(ctx, 0x002E5C38);
    TAIL_CALL(RECOMP_ORIGINAL(0x002E5C38));
}
RECOMP_OVERRIDE(0x002E5D4C) {
    report(ctx, 0x002E5D4C);
    TAIL_CALL(RECOMP_ORIGINAL(0x002E5D4C));
}
/* The engine's per-channel pause: r1 = 1 pause / 0 resume, r2 = channel. */
RECOMP_OVERRIDE(0x002E58F4) {
    report(ctx, 0x002E58F4);
    TAIL_CALL(RECOMP_ORIGINAL(0x002E58F4));
}
/* The generic pause setter the stream's channel goes through. */
RECOMP_OVERRIDE(0x002EB150) {
    report(ctx, 0x002EB150);
    TAIL_CALL(RECOMP_ORIGINAL(0x002EB150));
}
/* The audio driver's voice enable: r0 = driver voice object, r1 = voice index.
 * This is the engine's own act of handing a voice to the DSP, not the title's
 * start entry, which only registers the sound. */
RECOMP_OVERRIDE(0x00180978) {
    report(ctx, 0x00180978);
    TAIL_CALL(RECOMP_ORIGINAL(0x00180978));
}
/* The audio driver's voice disable, the counterpart of the enable above. */
RECOMP_OVERRIDE(0x0017CAC0) {
    report(ctx, 0x0017CAC0);
    TAIL_CALL(RECOMP_ORIGINAL(0x0017CAC0));
}
/* The audio driver's voice configuration writer: buffers, address, format, position. */
RECOMP_OVERRIDE(0x001811A4) {
    report(ctx, 0x001811A4);
    TAIL_CALL(RECOMP_ORIGINAL(0x001811A4));
}
/* The title's own pause and resume of the hosted sound: 0x002EC0A4 pauses, 0x002EBF7C
 * resumes. They are the decision the host follows instead of the pause byte it writes. */
RECOMP_OVERRIDE(0x002EC0A4) {
    report(ctx, 0x002EC0A4);
    TAIL_CALL(RECOMP_ORIGINAL(0x002EC0A4));
}
RECOMP_OVERRIDE(0x002EBF7C) {
    report(ctx, 0x002EBF7C);
    TAIL_CALL(RECOMP_ORIGINAL(0x002EBF7C));
}
