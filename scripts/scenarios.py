#!/usr/bin/env python3
"""Scenario-driven subsystem tests for open-pokered.

Complements the milestone playthrough (playthrough.py) with non-linear
tests: instead of walking m01→m52, each scenario constructs a minimal
state through the debug protocol's seeding commands (warp / give_pokemon /
give_item / start_wild_battle / save) and then drives ONE subsystem with
real button input, asserting only what is read back over the protocol
(state / party / bag / flags). Black-box on the running game — nothing is
asserted from engine internals.

A milestone proves "the game can be played this far"; a scenario proves
"this subsystem behaves as specified". Use milestones for progression
regressions (a fresh full run is the final verdict); use scenarios when a
change touches battle / items / save / menus and you want a verdict in
seconds instead of minutes.

Usage:
    python3 scripts/scenarios.py [--list] [--only s01,s05] [--skip s06]
"""
import argparse
import shutil
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from playthrough import (  # noqa: E402
    Game,
    NavError,
    m01_boot,
    m02_oak_speech,
    m03_leave_house,
    resume_reentry,
)

SCENARIOS = []


def scenario(sid, desc):
    def deco(fn):
        SCENARIOS.append((sid, desc, fn))
        return fn
    return deco


# ── shared boot helpers ─────────────────────────────────────────────────
def boot_starter(g, species="Bulbasaur", level=5):
    """Power-on into the bedroom overworld, then seed a party member.

    Skips Oak's lab entirely: give_pokemon writes straight into the
    save-data party (the same path starter scripts use), so battle /
    bag / save scenarios never re-walk m04/m05."""
    m01_boot(g)
    m02_oak_speech(g)
    r = g.d.cmd(cmd="give_pokemon", species=species, level=level)
    assert r["ok"], r
    return g.st()


def snapshot(g):
    """Everything a save roundtrip must reproduce."""
    s = g.st()
    party = g.d.cmd(cmd="get_party")["data"]
    bag = g.d.cmd(cmd="get_bag")["data"]
    return {"map": s["map_name"], "x": s["player_x"], "y": s["player_y"],
            "money": s["money"], "party": party, "bag": bag}


def bag_qty(g, name):
    for it in g.d.cmd(cmd="get_bag")["data"]:
        if it["item"] == name:
            return it["qty"]
    return 0


def throw_balls_until_caught(g, max_balls):
    """Throw Poké Balls from the battle BAG until the wild battle ends in
    a catch, then return the number of balls spent. Full-HP catch odds
    are ~1/3 per ball, so callers should budget >=20 (weakening first
    risks a KO and ending the battle the wrong way). Asserts if the
    budget runs out; the caller must dismiss the dex-registration
    screen afterwards (`dismiss_dex_screen`)."""
    throws = 0
    initial = g.st()
    initial_balls = next((row["qty"] for row in initial["battle_inventory"]
                          if row["item"] == "PokeBall"), 0)
    # A throw spans ball animation, result text and the foe's action. Budget
    # game frames rather than eight UI polls per ball, and let the final
    # permitted throw finish before deciding that the budget is exhausted.
    deadline = initial["frame_count"] + max_balls * 3000
    while True:
        s = g.st()
        if s["screen"] != "battle":
            return throws
        remaining = next((row["qty"] for row in s["battle_inventory"]
                          if row["item"] == "PokeBall"), 0)
        throws = initial_balls - remaining
        ph = s["battle_phase"]
        if s["frame_count"] >= deadline:
            raise AssertionError(f"catch timed out after {throws} balls: {ph}")
        if ph == "PlayerMenu":
            if throws >= max_balls:
                raise AssertionError(f"catch failed after {throws} completed throws")
            # FIGHT TL / PKMN TR / BAG BL / RUN BR.
            g.d.drive(["down", "left"], frames=10)
            g.tap("a", 4)
            g.step(10)
        elif ph == "BagSelect":
            assert throws < max_balls, (throws, ph)
            g.tap("a", 4)  # slot 0 is the only item: the ball
            g.step(10)
        else:
            g.tap("a", 10)  # used-ball / miss text, animation, foe's action
            g.step(10)



def dismiss_dex_screen(g):
    """Dismiss dex registration and decline the post-capture nickname."""
    for _ in range(20):
        s = g.st()
        if s["screen"] == "overworld":
            return
        # Dex entry returns to the battle-owned AskName flow. Alternating
        # B/A blindly can select YES as its question opens the choice, then
        # edit the naming grid forever. Observe the modal and decline it.
        if s["screen"] == "pokedex" or s.get("capture_phase") == "Choice":
            g.tap("b", 10)
        else:
            g.tap("a", 10)
        g.step(10)
    raise AssertionError(f"never returned to the overworld: "
                         f"{g.st()}")


# ── seeding / observation ───────────────────────────────────────────────
@scenario("s01-bag-seed", "give_item lands in the bag; unknown items rejected")
def s01_bag_seed(g):
    for item, qty in (("POKE_BALL", 10), ("POTION", 3)):
        r = g.d.cmd(cmd="give_item", item=item, qty=qty)
        assert r["ok"], r
    bag = {i["item"]: i["qty"] for i in g.d.cmd(cmd="get_bag")["data"]}
    assert bag.get("PokeBall") == 10, bag
    assert bag.get("Potion") == 3, bag
    r = g.d.cmd(cmd="give_item", item="NOT_AN_ITEM", qty=1)
    assert not r["ok"] and "unknown item" in r.get("error", ""), r
    g.evidence("s01")


@scenario("s02-party-seed", "give_pokemon appends in order; leader is first")
def s02_party_seed(g):
    for sp, lv in (("Bulbasaur", 5), ("Pidgey", 4), ("Rattata", 3)):
        r = g.d.cmd(cmd="give_pokemon", species=sp, level=lv)
        assert r["ok"], r
    s = g.st()
    assert s["party_count"] == 3, s["party_count"]
    party = g.d.cmd(cmd="get_party")["data"]
    assert [p["species"] for p in party] == \
        ["Bulbasaur", "Pidgey", "Rattata"], party
    assert [p["level"] for p in party] == [5, 4, 3], party
    g.evidence("s02")


# ── battle flow ─────────────────────────────────────────────────────────
@scenario("s03-wild-run", "wild battle: RUN escapes without moving the player")
def s03_wild_run(g):
    st = boot_starter(g, "Bulbasaur", 5)
    here = (st["map_name"], st["player_x"], st["player_y"])
    r = g.d.cmd(cmd="start_wild_battle", species="Pidgey", level=3)
    assert r["ok"], r
    g.wait("screen=battle", 600)
    g.battle_loop(prefer="run")
    g.wait("not_battle", 1800)
    s = g.st()
    assert s["screen"] == "overworld", s["screen"]
    assert (s["map_name"], s["player_x"], s["player_y"]) == here, (here, s)
    g.evidence("s03")


@scenario("s04-wild-win", "wild battle: winning grants experience")
def s04_wild_win(g):
    boot_starter(g, "Bulbasaur", 10)
    exp0 = g.d.cmd(cmd="get_party")["data"][0]["experience"]
    r = g.d.cmd(cmd="start_wild_battle", species="Caterpie", level=2)
    assert r["ok"], r
    g.wait("screen=battle", 600)
    g.battle_loop(prefer="fight")
    g.wait("not_battle", 1800)
    s = g.st()
    assert s["screen"] == "overworld", s["screen"]
    exp1 = g.d.cmd(cmd="get_party")["data"][0]["experience"]
    assert exp1 > exp0, (exp0, exp1)
    g.evidence("s04")


@scenario("s05-wild-catch", "throwing Poké Balls from the battle bag catches")
def s05_wild_catch(g):
    boot_starter(g, "Bulbasaur", 8)
    # Weakening risks a KO (L8 vs L3) and a weak one-hit fight on the
    # wrong side of the catch formula — brute force instead: at full HP
    # each ball lands ~1/3, so 20 balls miss together ~0.03% of runs.
    r = g.d.cmd(cmd="give_item", item="POKE_BALL", qty=20)
    assert r["ok"], r
    r = g.d.cmd(cmd="start_wild_battle", species="Caterpie", level=3)
    assert r["ok"], r
    g.wait("screen=battle", 600)
    throw_balls_until_caught(g, 20)
    dismiss_dex_screen(g)
    s = g.st()
    assert s["party_count"] == 2, s
    party = g.d.cmd(cmd="get_party")["data"]
    assert party[1]["species"] == "Caterpie", party[1]["species"]
    left = bag_qty(g, "PokeBall")
    assert 0 <= left < 20, left
    g.evidence("s05")


@scenario("s06-blackout", "total party KO: whiteout respawns at home, party healed")
def s06_blackout(g):
    boot_starter(g, "Rattata", 2)
    money0 = g.st()["money"]
    r = g.d.cmd(cmd="start_wild_battle", species="Beedrill", level=30)
    assert r["ok"], r
    g.wait("screen=battle", 600)
    g.battle_loop(prefer="fight")       # a L2 cannot win; we mean to lose
    g.wait("not_battle", 1800)
    g.cutscene()
    g.wait("screen=overworld", 1800)
    s = g.st()
    assert s["screen"] == "overworld", s["screen"]
    assert s["map_name"] in ("RedsHouse1F", "RedsHouse2F", "PalletTown"), \
        s["map_name"]
    party = g.d.cmd(cmd="get_party")["data"]
    assert all(p["current_hp"] == p["max_hp"] for p in party), party
    # The engine starts a new game at ¥0, so the loss penalty can't be
    # observed here — respawn + full heal is the assertable contract.
    print(f"   blackout: money {money0} -> {s['money']}, "
          f"respawn {s['map_name']} ({s['player_x']},{s['player_y']})")
    g.evidence("s06")


# ── save / menus ────────────────────────────────────────────────────────
@scenario("s07-save-roundtrip", "save → fresh boot → CONTINUE restores everything")
def s07_save_roundtrip():
    save_path = Path(tempfile.mkdtemp(prefix="pokered-scenario-")) / "rt.sav"
    try:
        g1 = Game(save_path=save_path)
        try:
            m01_boot(g1)
            m02_oak_speech(g1)
            r = g1.d.cmd(cmd="give_pokemon", species="Pidgey", level=6)
            assert r["ok"], r
            r = g1.d.cmd(cmd="give_item", item="POTION", qty=5)
            assert r["ok"], r
            before = snapshot(g1)
            r = g1.d.cmd(cmd="save")
            assert r["ok"], r
            assert save_path.exists() and save_path.stat().st_size > 0
        finally:
            g1.close()
        g2 = Game(save_path=save_path)
        try:
            resume_reentry(g2)
            after = snapshot(g2)
            assert after == before, (before, after)
        finally:
            g2.close()
        print(f"   roundtrip restored {before['map']} ({before['x']},{before['y']}) "
              f"party={len(before['party'])} bag={len(before['bag'])}")
    finally:
        shutil.rmtree(save_path.parent, ignore_errors=True)


def wait_pause_ready(g):
    """Wait neutrally for DisplayTextID and the menu cursor delay to finish."""
    for _ in range(120):
        state = g.st()
        assert state["screen"] == "start-menu", state["screen"]
        menu = state["field_menu"]
        if menu["ready_for_input"]:
            return menu
        g.step(1)
    raise AssertionError("START menu never became ready for input")


def pause_menu(g):
    """Open START and return only once its input owner is ready."""
    for _ in range(20):
        g.tap("start", 20)
        state = g.st()
        if state["screen"] != "overworld":
            wait_pause_ready(g)
            return state["screen"]
    raise AssertionError("START did not open the pause menu")


def open_pause_entry(g, item):
    """Select a named observed entry with real direction/confirm input."""
    menu = wait_pause_ready(g)
    assert item in menu["items"], (item, menu)
    for _ in range(len(menu["items"])):
        menu = wait_pause_ready(g)
        if menu["items"][menu["cursor"]] == item:
            g.tap("a", 10)
            g.step(20)
            return
        g.tap("down", 10)
    raise AssertionError(f"START never selected {item}: {g.st()['field_menu']}")


@scenario("s08-start-menu", "START menu: party submenu opens; EXIT returns control")
def s08_start_menu(g):
    boot_starter(g, "Bulbasaur", 5)
    r = g.d.cmd(cmd="give_item", item="POTION", qty=2)
    assert r["ok"], r
    menu = pause_menu(g)
    print(f"   pause menu screen: {menu}")
    # With no dex, the initial entry is POKéMON. Verify the actual submenu.
    entry = wait_pause_ready(g)
    assert entry["items"][entry["cursor"]] == "Pokemon", entry
    open_pause_entry(g, "Pokemon")
    g.wait("screen=party", 600)
    print(f"   first-entry screen: {g.st()['screen']}")
    for _ in range(20):
        g.tap("b", 10)
        if g.st()["screen"] == menu:
            break
    else:
        raise AssertionError(f"never returned to {menu}")
    # Observe the menu's rebuilt entry/readiness instead of sending A into
    # its preparation frames or opening unrelated SAVE/OPTION screens.
    open_pause_entry(g, "Exit")
    g.wait("screen=overworld", 600)
    g.evidence("s08")


@scenario("s09-options", "OPTIONS: text speed toggle takes effect and persists")
def s09_options(g):
    boot_starter(g, "Bulbasaur", 5)
    ts0 = g.st()["text_speed_delay_frames"]
    pause_menu(g)
    open_pause_entry(g, "Option")
    opt = g.st()["screen"]
    assert opt == "options", f"OPTION never opened: {opt}"
    print(f"   options screen: {opt} text_speed {ts0}")
    # Text Speed is the first row: left/right cycles FAST/MEDIUM/SLOW.
    seen = {}
    for _ in range(30):
        ts = g.st()["text_speed_delay_frames"]
        seen[ts] = seen.get(ts, 0) + 1
        if ts != ts0:
            break
        g.tap("left", 8)
    else:
        raise AssertionError(f"text speed never moved: {seen}")
    changed_speed = g.st()["text_speed_delay_frames"]
    for _ in range(20):
        g.tap("b", 10)
        if g.st()["screen"] == "overworld":
            break
    else:
        raise AssertionError("OPTIONS never returned to the overworld")
    # START preserves its last selected entry. Select the observed OPTION
    # again rather than moving four more rows from the saved cursor.
    pause_menu(g)
    open_pause_entry(g, "Option")
    assert g.st()["screen"] == "options", g.st()["screen"]
    ts1 = g.st()["text_speed_delay_frames"]
    assert ts1 == changed_speed and ts1 != ts0, (ts0, changed_speed, ts1)
    print(f"   text_speed {ts0} -> {ts1} (persisted)")
    for _ in range(20):
        g.tap("b", 10)
        if g.st()["screen"] == "overworld":
            break
    else:
        raise AssertionError("OPTIONS never returned to the overworld after reopen")
    g.evidence("s09")


@scenario("s10-npcs", "get_npcs: live NPCs report sane fields on the current map")
def s10_npcs(g):
    st = boot_starter(g, "Bulbasaur", 5)
    m03_leave_house(g)               # stairs → 1F → PalletTown
    npcs = g.d.cmd(cmd="get_npcs")["data"]
    npcs = npcs.get("npcs", npcs) if isinstance(npcs, dict) else npcs
    assert npcs, "no NPCs reported on PalletTown"
    for n in npcs:
        for f in ("x", "y"):
            assert f in n, n
    live = {(n["x"], n["y"]) for n in npcs
            if n.get("visible", True) and (n["x"], n["y"]) != (-1, -1)}
    assert live, npcs
    print(f"   PalletTown NPCs: {sorted(live)}")
    g.evidence("s10")


@scenario("s11-forced-switch", "fainted leader → live replacement → battle victory")
def s11_forced_switch(g):
    boot_starter(g, "Magikarp", 1)
    assert g.d.cmd(cmd="give_pokemon", species="Wartortle", level=50)["ok"]
    assert g.d.cmd(cmd="start_wild_battle", species="Rattata", level=10)["ok"]
    g.smart_moves = True
    observed = set()
    original_state = g.st

    def observe():
        state = original_state()
        observed.add(state["battle_phase"])
        return state

    g.st = observe
    try:
        g.battle_loop()
    finally:
        g.st = original_state
    state = g.st()
    assert "PlayerFaintSwitch" in observed, observed
    assert state["screen"] == "overworld", state["screen"]
    assert state["party"][0]["hp"] == 0, state["party"]
    assert state["party"][1]["hp"] > 0, state["party"]
    assert state["battle_live"]["enemy"]["hp"] == 0, state["battle_live"]
    g.evidence("s11")


@scenario("s12-postgame-legendaries",
          "champion snapshot → Moltres, Articuno (Seafoam puzzle), Cerulean Cave Mewtwo + CONTINUE")
def s12_postgame_legendaries():
    from save_builder import SaveBuilder
    from playthrough_late import m50_moltres, m51_articuno, m52_mewtwo
    tmp = Path(tempfile.mkdtemp(prefix="pokered-postgame-"))
    try:
        snap_path = tmp / "champion_postgame.json"
        save_path = tmp / "postgame.sav"
        sb = SaveBuilder()
        sb.champion(team=[
            ("Venusaur", 65, ["SleepPowder", "RazorLeaf", "Cut", "MegaDrain"]),
            ("Lapras", 58, ["Surf", "Strength", "IceBeam", "BodySlam"]),
            ("Zapdos", 65, ["Fly", "Thunderbolt", "DrillPeck", "ThunderWave"]),
        ])
        sb.visited_towns([
            "PalletTown", "ViridianCity", "PewterCity", "CeruleanCity",
            "LavenderTown", "VermilionCity", "CeladonCity", "FuchsiaCity",
            "CinnabarIsland", "IndigoPlateau", "SaffronCity",
        ])
        sb.give_item("MASTER_BALL", 1)
        sb.give_item("ULTRA_BALL", 50)
        sb.give_item("FULL_RESTORE", 20)
        sb.give_item("REVIVE", 10)
        sb.position("PalletTown", 5, 6)
        sb.write(snap_path)

        g = Game(save_path=save_path, snapshot=snap_path)
        try:
            resume_reentry(g)
            m50_moltres(g)
            m51_articuno(g)
            m52_mewtwo(g)
            party_species = [m["species"] for m in g.st()["party"]]
            for sp in ("Moltres", "Articuno", "Mewtwo"):
                assert sp in party_species, f"{sp} missing from post-game party: {party_species}"
            print(f"   postgame party: {party_species}")
            g.evidence("s12")
        finally:
            g.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


@scenario("s13-sidequest-fossils-dojo",
          "Museum Old Amber → Cinnabar fossil revivals (Aerodactyl + Omanyte) → Fighting Dojo Hitmonlee")
def s13_sidequest_fossils_dojo():
    from sidequests import s13_fossils_dojo
    s13_fossils_dojo()


@scenario("s14-sidequest-bike-rods-aides",
          "Fan Club Bike Voucher → Bicycle → Old/Good/Super Rods → Oak's 3 Aides (HM05/Itemfinder/ExpAll)")
def s14_sidequest_bike_rods_aides():
    from sidequests import s14_bike_rods_aides
    s14_bike_rods_aides()


@scenario("s15-sidequest-celadon-saffron",
          "Celadon Eevee + 151 Diploma + Coin Case & Prize Abra + Route16 Snorlax + Copycat TM31")
def s15_sidequest_celadon_saffron():
    from sidequests import s15_celadon_saffron
    s15_celadon_saffron()


@scenario("s16-sidequest-trades-daycare-rater",
          "Vermilion Trade (DUX) → Route 5 Daycare EXP growth → Lavender Name Rater OT guard & rename")
def s16_sidequest_trades_daycare_rater():
    from sidequests import s16_trades_daycare_rater
    s16_trades_daycare_rater()


@scenario("s17-pc-storage-overflow",
          "full-party catch → Box 1 overflow & full-box ball block → Item PC + Bill's PC deposit/withdraw/release/ChangeBox auto-save + CONTINUE")
def s17_pc_storage_overflow():
    from thematic_regressions import s17_pc_storage_overflow
    s17_pc_storage_overflow()


@scenario("s18-zh-pinyin-and-continue",
          "Chinese LanguageSelect → Pinyin IME ('小红'/'小绿') → Chinese dialogue & 是/否 starter choice → START SAVE + separate-process CONTINUE")
def s18_zh_pinyin_and_continue():
    from thematic_regressions import s18_zh_pinyin_and_continue
    s18_zh_pinyin_and_continue()


@scenario("s19-evolution-cancel-and-stones",
          "Rare Candy Lv16 B-cancel → Lv17 re-trigger into Ivysaur → Water Stone Eevee into Vaporeon (ignores B) + visual checks")
def s19_evolution_cancel_and_stones():
    from thematic_regressions import s19_evolution_cancel_and_stones
    s19_evolution_cancel_and_stones()


@scenario("s20-safari-zone-hunt",
          "Safari Zone ¥500 entry → Bait/Ball 2x2 battle capture & HUD visual diff → Leaving early NO/YES + low-money gate refusal")
def s20_safari_zone_hunt():
    from thematic_regressions import s20_safari_zone_hunt
    s20_safari_zone_hunt()


@scenario("s21-fishing-flash-field-items-moves",
          "OldRod fishing Magikarp + Exp.All bench EXP + Softboiled + Teleport + Itemfinder + RockTunnel HM05 Flash brightening & Dig")
def s21_fishing_flash_field_items_moves():
    from thematic_regressions import s21_fishing_flash_field_items_moves
    s21_fishing_flash_field_items_moves()


@scenario("s22-blackout-money-and-hof-rematch",
          "non-zero money whiteout halving + Champion rematch → 2nd Hall of Fame & credits autosave → CONTINUE + League PC multi-team viewer")
def s22_blackout_money_and_hof_rematch():
    from thematic_regressions import s22_blackout_money_and_hof_rematch
    s22_blackout_money_and_hof_rematch()


@scenario("s23-slots-and-obedience",
          "Game Corner slot machine bet/spin/3-reel stop & coin settlement + 0-badge traded Lv100 disobedience vs Earth Badge obedience")
def s23_slots_and_obedience():
    from thematic_regressions import s23_slots_and_obedience
    s23_slots_and_obedience()


@scenario("s24-overworld-hms-and-guards",
          "Cut (tree + tall grass) + Fly TownMap + Surf (mount/menu-dismount/fast-current) + Strength (slide/hole/map-reset) + badge/terrain/HP guards")
def s24_overworld_hms_and_guards():
    from thematic_regressions import s24_overworld_hms_and_guards
    s24_overworld_hms_and_guards()


@scenario("s25-shop-vending-and-bag-items",
          "Poké Mart buy/sell/guards + Bag Toss/Key-Item guards + Vending/FilterBag TM13 + Saffron guard + HM-delete/Vitamin/PP-Up/Ether/Repel/EscapeRope/PokéDoll")
def s25_shop_vending_and_bag_items():
    from thematic_regressions_extra import s25_shop_vending_and_bag_items
    s25_shop_vending_and_bag_items()


@scenario("s26-gen1-battle-mechanics",
          "Substitute doll visual swap/absorb/break + Ditto Transform sprite/5-PP/revert + X Attack + PokéFlute wake + Hyper Beam KO bypass vs recharge + 0-PP Struggle")
def s26_gen1_battle_mechanics():
    from thematic_regressions_extra import s26_gen1_battle_mechanics
    s26_gen1_battle_mechanics()


@scenario("s27-overworld-hazards-mazes-and-screens",
          "Overworld poison tick -> faint -> money-halving blackout + Spin tiles + Elevator floor menu + Warp pads + Mansion switch + Pokédex List/Entry/Area & TrainerCard visuals")
def s27_overworld_hazards_mazes_and_screens():
    from thematic_regressions_extra import s27_overworld_hazards_mazes_and_screens
    s27_overworld_hazards_mazes_and_screens()


@scenario("s28-link-cable-trade-and-battle",
          "Dual-process TCP Link Cable: Receptionist -> TradeCenter Kadabra<->Machoke exchange + trade evolution (Machamp/Alakazam) + CONTINUE + Colosseum battle")
def s28_link_cable_trade_and_battle():
    from thematic_regressions_extra import s28_link_cable_trade_and_battle
    s28_link_cable_trade_and_battle()


@scenario("s29-save-guards-and-soft-reset",
          "SaveMenu different-player ConfirmOverwrite (NO preserves bytes vs YES overwrites + CONTINUE) + corrupted Bank-1 checksum rejection + A+B+Start+Select soft reset")
def s29_save_guards_and_soft_reset():
    from thematic_regressions_extra import s29_save_guards_and_soft_reset
    s29_save_guards_and_soft_reset()


# ── runner ──────────────────────────────────────────────────────────────
def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", action="store_true")
    ap.add_argument("--only", default=None,
                    help="comma-separated scenario ids to run")
    ap.add_argument("--skip", default=None,
                    help="comma-separated scenario ids to skip")
    args = ap.parse_args()

    if args.list:
        for sid, desc, _ in SCENARIOS:
            print(f"{sid}: {desc}")
        return

    only = args.only.split(",") if args.only else None
    skip = set(args.skip.split(",")) if args.skip else set()
    picked = [(sid, d, fn) for sid, d, fn in SCENARIOS
              if (only is None or any(sid.startswith(p) for p in only))
              and not any(sid.startswith(p) for p in skip)]
    if not picked:
        print("no scenarios selected", file=sys.stderr)
        return sys.exit(1)

    fails = []
    for sid, desc, fn in picked:
        print(f"== {sid}: {desc}", flush=True)
        t0 = time.time()
        try:
            if fn.__code__.co_argcount == 0:
                fn()
            else:
                g = Game()
                try:
                    fn(g)
                finally:
                    g.close()
            print(f"   PASS ({time.time()-t0:.1f}s)", flush=True)
        except Exception as e:
            print(f"   FAIL: {type(e).__name__}: {e}", flush=True)
            fails.append(sid)
    n = len(picked)
    print(f"SCENARIOS {n - len(fails)}/{n} PASS"
          + (f" (failed: {', '.join(fails)})" if fails else ""))
    return sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
