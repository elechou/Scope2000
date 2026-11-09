# q-axis current reference ladder — Script Runner example.
#
# TEMPLATE ONLY. Scope2000 runs the active project's workspace script:
# <CCS project>/.scope2000/script.py when a CCS project is bound, otherwise
# the script.py in the project's workspace folder (the path is shown in the
# Script Runner status bar). Copy this there to run it.
#
# Per level: write the reference -> let the loop settle -> wait one full
# record -> grab the Wave view -> gate on the measured mean -> save the
# capture and one run_log row.
#
# HOW CAPTURE WORKS HERE: v2k_capture() takes a snapshot of the Wave view
# exactly as it stands — the same data on screen, nothing started, nothing
# waited for. The script owns the timing: after changing anything, wait at
# least one full record (points x sample period) before grabbing.
#
# !! The acquisition must be RUNNING (Stream, or Capture with the trigger you
# !! want) before RUN, and the Time Series pane must contain iq_fb, speed_fb.
# !! Variable names below are placeholders: replace them with the descriptor
# !! names of your firmware. Only parameters are writable.
# !! Keep scripts ASCII/English only — the UI font has no CJK glyphs.
# !! Fast protection lives in the firmware, not up here.

LEVELS = [2.0, 4.0, 6.0, 8.0]   # iq reference levels [A], in order
TOLERANCE = 0.3                 # allowed |mean(iq_fb) - level| [A]

# Device variables: every name is checked against the descriptor catalog here.
iq_ref = v2k_var("iq_ref")
id_ref = v2k_var("id_ref")
iq_fb = v2k_var("iq_fb")
speed_fb = v2k_var("speed_fb")
vdc = v2k_var("v2k_adc.voltage.vt1")

v2k_step("preflight")
# Ordered writes applied in one parameter commit on any abort.
v2k_on_abort([
    (iq_ref, 0.0),
    (id_ref, 0.0),
])
if not v2k_connected():
    v2k_abort("device not connected")
if not v2k_system_running():
    v2k_abort("user system is not RUNNING - start it from the System panel")

v2k_wave_prescaler(10)          # one sample every 10 control ticks
v2k_wave_record_pts(4000)       # 4000 x 10 ticks: 2.0 s at a 20 kHz control tick
v2k_set_data_dir("captures/iq_ladder")
v2k_confirm("Check: acquisition running, load machine locked, pane = iq_fb, speed_fb?")

id_ref.write(0.0)
for level in LEVELS:
    v2k_step(f"iq {level:.1f} A")
    iq_ref.write(level)
    v2k_wait_ms(1000)           # loop settles
    v2k_wait_ms(2500)           # >= one full record (2.0 s) after settling, + margin
    c = v2k_capture()
    mean_iq = c[iq_fb].mean()
    if abs(mean_iq - level) > TOLERANCE:
        v2k_abort(f"iq {level:.1f} A: measured mean {mean_iq:.3f} A is off")
    c.save_csv(f"iq_{level:.1f}A_{v2k_timestamp()}")
    v2k_log_run(
        level=level,
        mean_iq=mean_iq,
        max_speed=c[speed_fb].max(),
        vdc=vdc.read(),
    )

v2k_step("done")
iq_ref.write(0.0)
v2k_notice(f"ladder complete: {len(LEVELS)} levels")
