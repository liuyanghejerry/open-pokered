"""Additional thematic E2E regression suites (s25-s29).

Covers the remaining five subsystem areas:
- s25: Poké Mart buy/sell/guards, Bag Toss/Key-Item guards, Vending Machine,
       FilterBag thirsty girl (TM13), Saffron guard, TM HM-delete guard,
       Vitamin stat_exp 25600 cap, PP Up + Ether, Repel, Escape Rope, Poké Doll.
- s26: Gen I battle mechanics & visual sprite transitions (Substitute doll,
       Ditto Transform sprite & 5-PP moveset, Hyper Beam KO recharge bypass vs
       survive recharge, X Attack stage boost, Poké Flute wake, 0-PP Struggle).
- s27: Overworld poison tick -> faint -> blackout, Spin tiles, Warp pads,
       Mansion secret switch, Elevator floor menu, Pokédex (List/Entry/Area
       habitat map) & Trainer Card (0 vs 8 badges) visual checks.
- s28: Dual-process Link Cable over TCP (--link-listen / --link-connect):
       Trade Center exchange + trade evolution (Kadabra -> Alakazam,
       Machoke -> Machamp) + Colosseum battle + separate-process CONTINUE.
- s29: Save overwrite confirmation (different player_id NO vs YES), corrupted
       SRAM checksum rejection, and 4-button soft reset (A+B+Start+Select).
"""
import json
import os
import re
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path

from playthrough import BIN, ROOT, Game, m01_boot, resume_reentry
from playthrough_late import (
    buy,
    elevator,
    lead_with,
    mansion_switch,
    open_start,
    require_flag,
    sell,
    talk_npc,
    teleport,
    wait_for_party_return,
)
from save_builder import SaveBuilder
from scenarios import bag_qty
from thematic_regressions import _collect_field_dialogue_and_close
from visual_check import assert_regions_differ, capture_frame


# ── Shared Bag / Mart / Item helpers for s25 ──────────────────────────────
def _open_bag_to_item(g, item_name):
    """Open START -> Item and move cursor onto ``item_name``."""
    open_start(g, "Item")
    for _ in range(30):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "bag", menu
        items = menu["items"]
        target = next((i for i, it in enumerate(items) if it["item"] == item_name), None)
        assert target is not None, f"{item_name} not in bag: {items}"
        if menu["cursor"] == target:
            return menu
        g.tap("up" if menu["cursor"] > target else "down", 8)
    raise AssertionError(f"failed to reach bag item {item_name}")


def _close_bag_and_start(g):
    """Back out of Bag -> StartMenu -> Overworld."""
    for _ in range(30):
        st = g.st()
        if st["screen"] == "overworld" and st.get("field_menu") is None:
            assert g.cutscene()
            return
        g.tap("b", 10)
    raise AssertionError(f"failed to close bag/start menu: {g.st()}")


def _mart_wait_main_menu(g):
    """Advance clerk greeting until Mart MainMenu is active and ready."""
    for _ in range(40):
        st = g.st()
        phase = st.get("shop_phase") or ""
        msg = st.get("shop_message") or {}
        if phase.startswith("MainMenu") and not msg.get("active"):
            return st
        if st.get("dialogue_state") or msg.get("waiting"):
            g.tap("a", 10)
        else:
            g.step(8)
    raise AssertionError(f"Mart MainMenu never became ready: {g.st()}")


def _mart_attempt_buy_expect_failure(g, stock_index, quantity):
    """Attempt a BUY of ``quantity`` at ``stock_index`` expecting failure text,
    capture the failure lines, and return to Mart MainMenu."""
    _mart_wait_main_menu(g)
    # Select BUY on MainMenu
    for _ in range(10):
        phase = g.st().get("shop_phase") or ""
        if "SelectItem" in phase and not (g.st().get("shop_message") or {}).get("active"):
            break
        if phase.startswith("MainMenu"):
            g.tap("a" if "Buy" in phase else "up", 8)
        else:
            g.step(8)
    # Move to stock_index
    for _ in range(15):
        phase = g.st().get("shop_phase") or ""
        cur = int(re.search(r"cursor: (\d+)", phase)[1])
        if cur == stock_index:
            g.tap("a", 8)
            break
        g.tap("down" if cur < stock_index else "up", 8)
    # Adjust quantity (wrapping down from 1 reaches 99 quickly if needed, up increments)
    for _ in range(20):
        phase = g.st().get("shop_phase") or ""
        assert "Quantity" in phase, phase
        q = int(re.search(r"quantity: (\d+)", phase)[1])
        if q == quantity:
            g.tap("a", 8)
            break
        g.tap("up", 6)
    else:
        raise AssertionError(f"quantity {quantity} not reached")
    # Confirm YES (or observe immediate insufficient-money failure before/after Confirm)
    failure_lines = []
    for _ in range(40):
        st = g.st()
        phase = st.get("shop_phase") or ""
        msg = st.get("shop_message") or {}
        lines = msg.get("lines") or []
        joined = " ".join(lines)
        if any(k in joined for k in ("enough money", "carry", "more items")):
            failure_lines = list(lines)
        if phase.startswith("MainMenu") and not msg.get("active") and failure_lines:
            return " ".join(failure_lines)
        if "Confirm" in phase and not msg.get("active"):
            g.tap("a" if "selected: Yes" in phase else "up", 8)
        elif msg.get("waiting"):
            g.tap("a", 10)
        elif "SelectItem" in phase and not msg.get("active") and failure_lines:
            g.tap("b", 10)
        else:
            g.step(8)
    raise AssertionError(f"expected buy failure never settled: lines={failure_lines} st={g.st()}")


def _mart_attempt_unsellable(g, bag_index):
    """Select SELL -> ``bag_index`` (a Key Item) and verify unsellable message."""
    _mart_wait_main_menu(g)
    for _ in range(10):
        phase = g.st().get("shop_phase") or ""
        msg = g.st().get("shop_message") or {}
        if "SelectItem" in phase and not msg.get("active"):
            break
        if phase.startswith("MainMenu") and not msg.get("active"):
            g.tap("a" if "Sell" in phase else "down", 8)
        elif msg.get("waiting"):
            g.tap("a", 8)
        else:
            g.step(8)
    for _ in range(25):
        phase = g.st().get("shop_phase") or ""
        cur = int(re.search(r"cursor: (\d+)", phase)[1])
        if cur == bag_index:
            g.tap("a", 10)
            break
        g.tap("down" if cur < bag_index else "up", 6)
    seen_unsellable = ""
    for _ in range(35):
        st = g.st()
        phase = st.get("shop_phase") or ""
        msg = st.get("shop_message") or {}
        joined = " ".join(msg.get("lines") or [])
        if "price" in joined.lower() or "can't" in joined.lower():
            seen_unsellable = joined
        if "SelectItem" in phase and not msg.get("active") and seen_unsellable:
            g.tap("b", 10)
            _mart_wait_main_menu(g)
            return seen_unsellable
        if phase.startswith("MainMenu") and not msg.get("active") and seen_unsellable:
            return seen_unsellable
        if msg.get("waiting"):
            g.tap("a", 10)
        else:
            g.step(8)
    raise AssertionError(f"expected unsellable key-item refusal, got seen={seen_unsellable!r} st={g.st()}")


def _mart_exit(g):
    """Exit Mart back to Overworld."""
    _mart_wait_main_menu(g)
    for _ in range(35):
        st = g.st()
        if st["screen"] == "overworld" and st.get("shop_phase") is None and not st.get("dialogue_state"):
            assert g.cutscene()
            return
        msg = st.get("shop_message") or {}
        if msg.get("waiting"):
            g.tap("a", 10)
        else:
            g.tap("b", 10)
    raise AssertionError(f"Mart never exited: {g.st()}")


def s25_shop_vending_and_bag_items():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s25-shop-items-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Poké Mart (visuals, buy, money guard, 20-slot full guard, sell, key-item guard, toss) ──
        snap1 = tmp / "mart.json"
        sav1 = tmp / "mart.sav"
        sb1 = SaveBuilder()
        sb1.party_add("Pikachu", 25, moves=["Thunderbolt", "QuickAttack", "None", "None"])
        sb1.money(1200)
        sb1.flag("EVENT_GOT_POKEDEX")
        sb1.flag("EVENT_GOT_OAKS_PARCEL")
        sb1.flag("EVENT_OAK_GOT_PARCEL")
        # 19 distinct bag items: Bicycle (Key Item at slot 0), Potion x2 (sellable),
        # Antidote + ParlyzHeal + 15 other fillers -> 19/20 slots!
        # ViridianMart sells: [POKE_BALL (¥200), ANTIDOTE, PARLYZ_HEAL, BURN_HEAL (¥250)].
        # Buying POKE_BALL x2 fills slot 20/20, so BURN_HEAL (not in bag!) triggers bag-full!
        sb1.give_item("BICYCLE", 1)
        sb1.give_item("POTION", 2)
        for filler in [
            "ANTIDOTE", "PARLYZ_HEAL", "ICE_HEAL", "AWAKENING", "FULL_HEAL",
            "SUPER_POTION", "HYPER_POTION", "MAX_POTION", "FULL_RESTORE",
            "REVIVE", "MAX_REVIVE", "FRESH_WATER", "SODA_POP", "LEMONADE",
            "ESCAPE_ROPE", "REPEL", "TOWN_MAP",
        ]:
            sb1.give_item(filler, 1)
        assert len(sb1.data["game_data"]["bag"]["items"]) == 19
        sb1.position("ViridianMart", 2, 5)
        sb1.last_map("ViridianCity")
        sb1.write(snap1)

        g1 = Game(save_path=sav1, snapshot=snap1, seed=42)
        try:
            resume_reentry(g1)
            g1.face("left")
            g1.tap("a", 16)
            _mart_wait_main_menu(g1)
            img_mart_main = capture_frame(g1, shots / "mart_main_menu.png")

            # Enter BUY list & Quantity selector for visual verification, then back out to MainMenu
            g1.tap("a", 12)
            for _ in range(20):
                st = g1.st()
                if "SelectItem" in (st.get("shop_phase") or "") and not (st.get("shop_message") or {}).get("active"):
                    break
                if (st.get("shop_message") or {}).get("waiting"):
                    g1.tap("a", 8)
                else:
                    g1.step(8)
            img_mart_buy_list = capture_frame(g1, shots / "mart_buy_list.png")
            assert_regions_differ(
                img_mart_main, img_mart_buy_list, 32, 8, 124, 96, min_ratio=0.04,
                msg="Mart BUY item list must visually replace MainMenu",
            )
            g1.tap("a", 12)
            assert "Quantity" in (g1.st().get("shop_phase") or ""), g1.st()
            img_mart_qty = capture_frame(g1, shots / "mart_buy_qty.png")
            assert_regions_differ(
                img_mart_buy_list, img_mart_qty, 64, 64, 96, 48, min_ratio=0.02,
                msg="Mart Quantity selector box must visually appear over the item list",
            )
            g1.tap("b", 10)
            g1.tap("b", 10)
            _mart_wait_main_menu(g1)

            # 1a. Buy PokeBall x2 (-¥400 -> ¥800, fills slot 20/20!) and return to MainMenu
            buy(g1, "PokeBall", stock_index=0, quantity=2)
            assert g1.st()["money"] == 800, g1.st()["money"]
            assert bag_qty(g1, "PokeBall") == 2
            assert len(g1.d.cmd(cmd="get_bag")["data"]) == 20

            # Re-open Mart to test money guard, 20-slot bag-full guard, key-item unsellable, and half-price sell
            g1.face("left")
            g1.tap("a", 16)
            msg_no_money = _mart_attempt_buy_expect_failure(g1, stock_index=0, quantity=5)
            assert "money" in msg_no_money.lower(), msg_no_money
            assert g1.st()["money"] == 800 and bag_qty(g1, "PokeBall") == 2

            msg_bag_full = _mart_attempt_buy_expect_failure(g1, stock_index=3, quantity=1)  # BurnHeal ¥250
            assert "carry" in msg_bag_full.lower() or "more" in msg_bag_full.lower(), msg_bag_full
            assert g1.st()["money"] == 800 and bag_qty(g1, "BurnHeal") == 0

            msg_key_unsellable = _mart_attempt_unsellable(g1, bag_index=0)  # Bicycle
            assert "price" in msg_key_unsellable.lower() or "can't" in msg_key_unsellable.lower(), msg_key_unsellable
            assert bag_qty(g1, "Bicycle") == 1 and g1.st()["money"] == 800

            # Sell Potion x2 (+¥300 -> ¥1100; sell() also closes Mart!)
            sell(g1, "Potion")
            assert g1.st()["money"] == 1100, g1.st()["money"]
            assert bag_qty(g1, "Potion") == 0

            # 1b. Bag TOSS guards: TownMap (Key Item -> TossRejected) & PokeBall (2 -> toss 1 -> 1 left)
            _open_bag_to_item(g1, "TownMap")
            g1.tap("a", 8)     # ActionMenu cursor=0 (USE)
            g1.tap("down", 8)  # cursor=1 (TOSS)
            g1.tap("a", 12)
            assert g1.st()["field_menu"]["phase"] == "TossRejected", g1.st()["field_menu"]
            for _ in range(15):
                if g1.st()["field_menu"]["phase"] == "Browsing":
                    break
                g1.tap("a", 10)  # dismiss "That's too important to toss!"
            assert g1.st()["field_menu"]["phase"] == "Browsing", g1.st()["field_menu"]
            assert bag_qty(g1, "TownMap") == 1
            _close_bag_and_start(g1)

            _open_bag_to_item(g1, "PokeBall")
            g1.tap("a", 8)
            g1.tap("down", 8)  # TOSS
            g1.tap("a", 10)    # TossQuantity { qty: 1 }
            assert "TossQuantity" in g1.st()["field_menu"]["phase"], g1.st()["field_menu"]
            g1.tap("a", 10)    # TossQuestion -> TossConfirm
            for _ in range(25):
                menu = g1.st().get("field_menu") or {}
                ph = menu.get("phase", "")
                if ph == "Browsing":
                    break
                g1.tap("a", 10)
            assert bag_qty(g1, "PokeBall") == 1
            _close_bag_and_start(g1)
            g1.evidence("s25-part1-mart-and-toss")
        finally:
            g1.close()

        # ── Part 2: Vending Machine, FilterBag TM13, HM-delete guard, Vitamins, PP Up, Ether ──
        snap2 = tmp / "vending_items.json"
        sav2 = tmp / "vending_items.sav"
        sb2 = SaveBuilder()
        sb2.party_add("Lapras", 50, moves=["Surf", "BodySlam", "Growl", "Sing"])
        # Pre-set Attack stat_exp to 25000 (one Protein reaches the 25600 vitamin cap!),
        # Surf pp_ups=3 & drained pp=5 (max PP with 3 PP Ups is 24), BodySlam pp_ups=0 (pp=15).
        sb2.data["party"][0]["stat_exp"] = [0, 25000, 0, 0, 0]
        sb2.data["party"][0]["pp_ups"] = [3, 0, 0, 0]
        sb2.data["party"][0]["pp"] = [5, 15, 40, 15]
        sb2.money(2000)
        sb2.flag("EVENT_GOT_POKEDEX")
        sb2.give_item("PROTEIN", 2)
        sb2.give_item("PP_UP", 2)
        sb2.give_item("ETHER", 1)
        sb2.position("CeladonMartRoof", 10, 2)
        sb2.write(snap2)

        g2 = Game(save_path=sav2, snapshot=snap2, seed=42)
        try:
            resume_reentry(g2)
            # 2a. Buy FreshWater from Rooftop Vending Machine at (10, 1)
            g2.face("up")
            g2.tap("a", 16)
            g2.dialogue_then_choice()
            g2.choose("FRESH WATER ¥200")
            assert g2.cutscene()
            assert g2.st()["money"] == 1800, g2.st()["money"]
            assert bag_qty(g2, "FreshWater") == 1

            # 2b. Give FreshWater to thirsty Little Girl (npc 2) via FilterBag -> receive TM13 (IceBeam)
            img_roof_before = capture_frame(g2, shots / "roof_before_filterbag.png")
            def _find_little_girl():
                data = g2.d.cmd(cmd="get_npcs")["data"]
                npcs = data.get("npcs", data) if isinstance(data, dict) else data
                return next(n for n in npcs if n["text_id"] == 2 and n.get("visible", True))

            for _ in range(6):
                npc2 = _find_little_girl()
                g2.approach_object(npc2["x"], npc2["y"], "CeladonMartRoof")
                cur2 = _find_little_girl()
                if (cur2["x"], cur2["y"]) != (npc2["x"], npc2["y"]):
                    continue
                g2.tap("a", 16)
                if g2.st().get("dialogue_state") or g2.st().get("choice") or g2.st().get("script_running"):
                    break
            else:
                raise AssertionError("Little Girl never settled for conversation on CeladonMartRoof")
            g2.dialogue_then_choice()
            g2.choose("YES")
            for _ in range(30):
                if g2.st()["screen"] == "filter-bag":
                    break
                if g2.st().get("dialogue_state"):
                    g2.tap("a", 8)
                else:
                    g2.step(8)
            assert g2.st()["screen"] == "filter-bag", g2.st()
            assert g2.st()["field_menu"]["items"] == ["FRESH_WATER"], g2.st()["field_menu"]
            img_filter_bag = capture_frame(g2, shots / "roof_filter_bag.png")
            assert_regions_differ(
                img_roof_before, img_filter_bag, 16, 16, 128, 96, min_ratio=0.05,
                msg="FilterBag drink menu must visually render over CeladonMartRoof",
            )
            g2.tap("a", 12)  # choose FRESH_WATER
            assert g2.cutscene()
            require_flag(g2, "EVENT_GOT_TM13")
            assert bag_qty(g2, "FreshWater") == 0
            assert bag_qty(g2, "Tm13") == 1

            # 2c. Teach TM13 (IceBeam) to 4-move Lapras: first verify Surf (HM) CANNOT be deleted,
            # then delete Sing (slot 3) to learn IceBeam!
            _open_bag_to_item(g2, "Tm13")
            g2.tap("a", 8)   # USE
            g2.tap("a", 12)
            for _ in range(6):
                menu = g2.st().get("field_menu") or {}
                if menu.get("kind") != "bag":
                    break
                ph = menu.get("phase", "")
                if ph.startswith("MachineBoot"):
                    g2.tap("a", 12)
                elif ph.startswith("MachineTeach"):
                    g2.tap("a", 12)
            # Select Lapras (slot 0)
            assert g2.st()["field_menu"]["kind"] == "party"
            g2.tap("a", 12)
            # Advance TryingToLearn -> ReplaceConfirm(yes=True) -> ChooseMove
            for _ in range(15):
                menu = g2.st()["field_menu"]
                if menu.get("machine_learning_phase") == "ChooseMove":
                    break
                g2.tap("a", 12)
            assert g2.st()["field_menu"]["machine_learning_phase"] == "ChooseMove"
            # Cursor 0 is Surf (HM): press A -> must refuse with MoveChoiceNotice ("HM techniques can't be deleted!")
            g2.tap("a", 12)
            hm_menu = g2.st()["field_menu"]
            assert hm_menu["phase"] == "MoveChoiceNotice", hm_menu
            assert "HM" in (hm_menu.get("notice") or ""), hm_menu
            g2.tap("a", 12)  # dismiss HM refusal -> back at ChooseMove!
            # Now move down to slot 3 (Sing) and forget it
            for _ in range(6):
                ph = g2.st()["field_menu"]["phase"]
                cur = int(re.search(r"cursor: (\d+)", ph)[1])
                if cur == 3:
                    g2.tap("a", 12)
                    break
                g2.tap("down", 8)
            # Dismiss Forgot -> Learned -> exit Bag/StartMenu
            for _ in range(30):
                menu = g2.st().get("field_menu")
                if menu is None:
                    break
                if menu.get("machine_learning_phase") or menu.get("phase", "").startswith("ItemUseNotice"):
                    g2.tap("a", 12)
                else:
                    g2.tap("b", 12)
            assert g2.cutscene()
            party_after_tm = g2.d.cmd(cmd="get_party")["data"][0]
            assert party_after_tm["moves"] == ["Surf", "BodySlam", "Growl", "IceBeam"], party_after_tm
            assert bag_qty(g2, "Tm13") == 0

            # 2d. Protein #1 (25000 < 25600 gate -> +2560 = 27560, boosts Attack) vs Protein #2 (>= 25600 -> refused!)
            atk_before = party_after_tm["attack"]
            _open_bag_to_item(g2, "Protein")
            g2.tap("a", 8)
            g2.tap("a", 12)  # PartyScreen
            g2.tap("a", 12)  # Lapras -> "Attack rose."
            assert "rose" in (g2.st()["field_menu"].get("notice") or "").lower(), g2.st()["field_menu"]
            g2.tap("a", 12)
            _close_bag_and_start(g2)
            p_vit1 = g2.d.cmd(cmd="get_party")["data"][0]
            assert p_vit1["stat_exp"][1] == 27560, p_vit1["stat_exp"]
            assert p_vit1["attack"] >= atk_before and bag_qty(g2, "Protein") == 1

            # Protein #2 at 25600 -> "It won't have any effect." and NOT consumed!
            _open_bag_to_item(g2, "Protein")
            g2.tap("a", 8)
            g2.tap("a", 12)
            g2.tap("a", 12)
            assert "effect" in (g2.st()["field_menu"].get("notice") or "").lower(), g2.st()["field_menu"]
            g2.tap("a", 12)
            _close_bag_and_start(g2)
            assert bag_qty(g2, "Protein") == 1

            # 2e. PP Up: slot 0 (Surf, already pp_ups=3) refused; slot 1 (BodySlam, 0->1, PP 15->18) succeeds!
            _open_bag_to_item(g2, "PpUp")
            g2.tap("a", 8)
            g2.tap("a", 12)
            g2.tap("a", 12)  # select Lapras -> ChooseMove
            g2.tap("a", 12)  # slot 0 (pp_ups == 3 -> maxed out refusal!)
            for _ in range(15):
                menu = g2.st().get("field_menu")
                if not menu or menu.get("kind") == "bag":
                    break
                ph = menu.get("phase", "")
                if "Notice" in ph:
                    g2.tap("a", 12)
                else:
                    g2.tap("b", 12)
            _close_bag_and_start(g2)
            assert bag_qty(g2, "PpUp") == 2, "maxed PP Up slot must not consume PpUp"

            _open_bag_to_item(g2, "PpUp")
            g2.tap("a", 8)
            g2.tap("a", 12)
            g2.tap("a", 12)  # select Lapras
            g2.tap("down", 8)  # slot 1 (BodySlam)
            g2.tap("a", 12)
            g2.tap("a", 12)  # dismiss "PP increased."
            _close_bag_and_start(g2)
            p_ppup = g2.d.cmd(cmd="get_party")["data"][0]
            assert p_ppup["pp_ups"][1] == 1 and p_ppup["pp"][1] == 18, p_ppup
            assert bag_qty(g2, "PpUp") == 1

            # 2f. Ether restores +10 PP to Surf (5 -> 15)
            _open_bag_to_item(g2, "Ether")
            g2.tap("a", 8)
            g2.tap("a", 12)
            g2.tap("a", 12)  # select Lapras -> ChooseMove
            g2.tap("a", 12)  # slot 0 (Surf: 5 -> 15)
            g2.tap("a", 12)  # dismiss "PP was restored."
            _close_bag_and_start(g2)
            p_ether = g2.d.cmd(cmd="get_party")["data"][0]
            assert p_ether["pp"][0] == 15 and bag_qty(g2, "Ether") == 0, p_ether
            g2.evidence("s25-part2-vending-tm-vitamins-pp")
        finally:
            g2.close()

        # ── Part 3: Saffron Thirsty Guard, Repel (100 steps + wore-off), Poké Doll & Escape Rope ──
        snap3 = tmp / "explore_items.json"
        sav3 = tmp / "explore_items.sav"
        sb3 = SaveBuilder()
        sb3.party_add("Lapras", 50, moves=["Surf", "IceBeam", "None", "None"])
        sb3.flag("EVENT_GOT_POKEDEX")
        sb3.give_item("FRESH_WATER", 1)
        sb3.give_item("REPEL", 1)
        sb3.give_item("POKE_DOLL", 1)
        sb3.give_item("ESCAPE_ROPE", 1)
        sb3.last_blackout_map("ViridianCity")
        sb3.position("Route7", 10, 10)
        sb3.write(snap3)

        g3 = Game(save_path=sav3, snapshot=snap3, seed=42)
        try:
            resume_reentry(g3)
            # 3a. Enter Route7Gate and cross gate column -> Guard drinks FreshWater & opens Saffron passage!
            g3.nav_warp(11, 10, "Route7", "Route7Gate", approach="right")
            g3.nav_warp(5, 3, "Route7Gate", "Route7")
            require_flag(g3, "EVENT_GAVE_SAFFRON_GUARDS_DRINK")
            assert bag_qty(g3, "FreshWater") == 0

            # 3b. Use Repel on Route1 grass -> sets repel_steps=100; walk in grass (zero wild battles & steps decrement!)
            assert g3.d.cmd(cmd="warp", map="Route1", x=11, y=28)["ok"]
            g3.wait("control_ready", 300)
            _open_bag_to_item(g3, "Repel")
            g3.tap("a", 8)
            g3.tap("a", 12)  # FieldMessage "RED used REPEL!"
            for _ in range(15):
                if g3.st()["field_menu"]["phase"] == "Browsing":
                    break
                g3.tap("a", 10)  # acknowledge FieldMessage -> Browsing
            _close_bag_and_start(g3)
            assert g3.st()["repel_steps"] == 100 and bag_qty(g3, "Repel") == 0
            # Walk back and forth on Route1 grass tiles to verify Repel decrements and blocks encounters
            steps_before = g3.st()["repel_steps"]
            g3.nav_to(11, 20, "Route1")
            g3.nav_to(11, 28, "Route1")
            assert g3.st()["screen"] == "overworld", "Lv50 lead with Repel must block Route1 wild encounters"
            assert g3.st()["repel_steps"] < steps_before, (steps_before, g3.st()["repel_steps"])

            # 3c. Poké Doll instant escape from wild battle
            assert g3.d.cmd(cmd="start_wild_battle", species="Pidgey", level=20)["ok"]
            g3.wait("screen=battle", 600)
            for _ in range(40):
                s = g3.st()
                if s["screen"] != "battle":
                    break
                ph = s["battle_phase"]
                if ph == "PlayerMenu":
                    g3.d.drive(["down", "left"], frames=10)  # BAG
                    g3.tap("a", 6)
                elif ph == "BagSelect":
                    items = [it["item"] for it in s["battle_bag"]["items"]]
                    target = items.index("PokeDoll")
                    cur = s["battle_bag"]["cursor"]
                    g3.tap("a" if cur == target else "down", 8)
                else:
                    g3.tap("a", 10)
            g3.wait("control_ready", 600)
            assert g3.st()["screen"] == "overworld" and bag_qty(g3, "PokeDoll") == 0

            # 3d. Escape Rope inside DiglettsCave -> warps back to last_blackout_map (ViridianCity)!
            assert g3.d.cmd(cmd="warp", map="DiglettsCave", x=5, y=5)["ok"]
            g3.wait("control_ready", 300)
            assert g3.pos()[0] == "DiglettsCave"
            _open_bag_to_item(g3, "EscapeRope")
            g3.tap("a", 8)
            g3.tap("a", 20)
            g3.step(50)
            g3.wait("control_ready", 600)
            assert g3.pos()[0] == "ViridianCity", g3.pos()
            assert bag_qty(g3, "EscapeRope") == 0
            g3.evidence("s25-part3-guard-repel-pokedoll-escaperope")
        finally:
            g3.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── Battle helpers for s26 ────────────────────────────────────────────────
def _battle_wait_player_menu_or_end(g, max_iters=120):
    """Advance battle dialogue/animations until PlayerMenu or overworld return.
    Also records whether ``player_recharging`` was observed True along the way."""
    saw_recharging = False
    for _ in range(max_iters):
        st = g.st()
        if st["screen"] != "battle":
            g.wait("control_ready", 600)
            return g.st(), saw_recharging
        live = st.get("battle_live") or {}
        if live.get("player_recharging"):
            saw_recharging = True
        if st.get("battle_phase") == "PlayerMenu":
            return st, saw_recharging
        g.tap("a", 10)
    raise AssertionError(f"battle neither reached PlayerMenu nor ended: {g.st()}")


def _battle_use_move(g, slot):
    """From PlayerMenu, select FIGHT -> move ``slot`` and advance through the turn."""
    st = g.st()
    assert st.get("battle_phase") == "PlayerMenu", st
    g.d.drive(["up", "left"], frames=6)
    g.tap("a", 8)
    for _ in range(15):
        st = g.st()
        if st.get("battle_phase") == "MoveSelect":
            break
        # Recharging or locked moves skip MoveSelect and immediately run the turn!
        if st.get("battle_phase") != "PlayerMenu":
            return _battle_wait_player_menu_or_end(g)
        g.tap("a", 8)
    for _ in range(20):
        st = g.st()
        if st.get("battle_phase") != "MoveSelect":
            break
        menu = st.get("battle_moves")
        if not menu:
            g.step(4)
            continue
        cur = menu["cursor"]
        if cur == slot:
            g.tap("a", 12)
            break
        g.tap("down" if cur < slot else "up", 6)
    return _battle_wait_player_menu_or_end(g)


def _battle_use_bag_item(g, item_name):
    """From PlayerMenu, open BAG -> select ``item_name`` and advance to next PlayerMenu."""
    st = g.st()
    assert st.get("battle_phase") == "PlayerMenu", st
    g.d.drive(["up", "left", "down"], frames=6)
    g.tap("a", 8)
    for _ in range(15):
        if g.st().get("battle_phase") == "BagSelect":
            break
        g.tap("a", 6)
    assert g.st().get("battle_phase") == "BagSelect", g.st()
    for _ in range(25):
        st = g.st()
        bag = st["battle_bag"]
        items = [it["item"] for it in bag["items"]]
        target = items.index(item_name)
        if bag["cursor"] == target:
            g.tap("a", 10)
            break
        g.tap("down" if bag["cursor"] < target else "up", 6)
    return _battle_wait_player_menu_or_end(g)


def _battle_run(g):
    """From PlayerMenu, select RUN and wait for overworld return."""
    st = g.st()
    assert st.get("battle_phase") == "PlayerMenu", st
    g.d.drive(["down", "right"], frames=6)
    g.tap("a", 12)
    st_after, _ = _battle_wait_player_menu_or_end(g)
    assert st_after["screen"] == "overworld", st_after


def s26_gen1_battle_mechanics():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s26-battle-mech-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Substitute doll creation, visual back-sprite swap, hit absorption & break ──
        snap1 = tmp / "substitute.json"
        sav1 = tmp / "substitute.sav"
        sb1 = SaveBuilder()
        sb1.party_add("Snorlax", 35, moves=["Substitute", "Amnesia", "BodySlam", "None"])
        sb1.flag("EVENT_GOT_POKEDEX")
        sb1.position("PalletTown", 5, 6)
        sb1.write(snap1)

        g1 = Game(save_path=sav1, snapshot=snap1, seed=42)
        try:
            resume_reentry(g1)
            # Machop Lv22 knows KarateChop + LowKick (100% damaging 2x super-effective moves):
            # hits the ~42-HP doll for ~18-24 damage so Turn 1 leaves the doll standing and
            # Turn 2-3 reliably shatters the doll without touching Snorlax's real HP!
            assert g1.d.cmd(cmd="start_wild_battle", species="Machop", level=22)["ok"]
            g1.wait("screen=battle", 600)
            st0, _ = _battle_wait_player_menu_or_end(g1)
            max_hp = st0["battle_live"]["player"]["max_hp"]
            expected_post_sub_hp = max_hp - (max_hp // 4)
            img_snorlax_before = capture_frame(g1, shots / "sub_1_snorlax_before.png")

            # Turn 1: Substitute creates doll (costs floor(max_hp/4)); Machop hits doll!
            st1, _ = _battle_use_move(g1, 0)
            assert st1["battle_live"]["player"]["hp"] == expected_post_sub_hp, (
                f"Doll must absorb Machop's Turn 1 attack: got hp={st1['battle_live']['player']['hp']} expected={expected_post_sub_hp}"
            )
            assert st1["battle_live"]["player_has_substitute"] is True, st1["battle_live"]
            assert st1["battle_live"]["player_substitute_hp"] > 0, st1["battle_live"]
            img_sub_doll = capture_frame(g1, shots / "sub_2_doll_active.png")
            assert_regions_differ(
                img_snorlax_before, img_sub_doll, 8, 40, 56, 56, min_ratio=0.08,
                msg="Player 7x7 back-sprite region must visually swap from Snorlax to Substitute doll",
            )

            # Use Amnesia (0 damage) until Machop breaks the Substitute doll!
            for _ in range(8):
                st_turn, _ = _battle_use_move(g1, 1)  # Amnesia
                if not st_turn["battle_live"]["player_has_substitute"]:
                    break
            assert g1.st()["battle_live"]["player_has_substitute"] is False, g1.st()["battle_live"]
            assert g1.st()["battle_live"]["player"]["hp"] == expected_post_sub_hp, (
                "Breaking Substitute must not spill overkill damage into Snorlax's real HP!"
            )
            img_snorlax_restored = capture_frame(g1, shots / "sub_3_snorlax_restored.png")
            assert_regions_differ(
                img_sub_doll, img_snorlax_restored, 8, 40, 56, 56, min_ratio=0.08,
                msg="Breaking Substitute must visually restore Snorlax's back-sprite",
            )

            # Finish Machop with Psychic
            for _ in range(4):
                st_end, _ = _battle_use_move(g1, 2)  # Psychic
                if st_end["screen"] == "overworld":
                    break
            assert g1.st()["screen"] == "overworld"
            g1.evidence("s26-part1-substitute-doll")
        finally:
            g1.close()

        # ── Part 2: Ditto Transform visual morph, copied moves + 5-PP rule, post-battle revert ──
        snap2 = tmp / "transform.json"
        sav2 = tmp / "transform.sav"
        sb2 = SaveBuilder()
        sb2.party_add("Ditto", 60, moves=["Transform", "None", "None", "None"])
        sb2.flag("EVENT_GOT_POKEDEX")
        sb2.position("PalletTown", 5, 6)
        sb2.write(snap2)

        g2 = Game(save_path=sav2, snapshot=snap2, seed=42)
        try:
            resume_reentry(g2)
            assert g2.d.cmd(cmd="start_wild_battle", species="Kadabra", level=25)["ok"]
            g2.wait("screen=battle", 600)
            _battle_wait_player_menu_or_end(g2)
            img_ditto_before = capture_frame(g2, shots / "transform_1_ditto.png")

            st_tf, _ = _battle_use_move(g2, 0)  # Transform
            live_tf = st_tf["battle_live"]
            assert live_tf["player_transformed"] is True, live_tf
            img_ditto_morphed = capture_frame(g2, shots / "transform_2_kadabra.png")
            assert_regions_differ(
                img_ditto_before, img_ditto_morphed, 8, 40, 56, 56, min_ratio=0.05,
                msg="Ditto back-sprite must visually morph into Kadabra after Transform",
            )
            copied_moves = [m for m in live_tf["player_moves"] if m != "None"]
            assert len(copied_moves) >= 2 and copied_moves != ["Transform"], live_tf
            for idx, mv in enumerate(live_tf["player_moves"]):
                if mv != "None":
                    assert 0 < live_tf["player_pp"][idx] <= 5, live_tf

            # Escape and verify persistent party Ditto reverted to Transform-only!
            _battle_run(g2)
            ditto_after = g2.d.cmd(cmd="get_party")["data"][0]
            assert ditto_after["species"] == "Ditto", ditto_after
            assert ditto_after["moves"] == ["Transform", "None", "None", "None"], ditto_after
            g2.evidence("s26-part2-transform-and-revert")
        finally:
            g2.close()

        # ── Part 3: X Attack, Poké Flute wake, Hyper Beam KO bypass vs survive recharge, 0-PP Struggle ──
        snap3 = tmp / "quirks.json"
        sav3 = tmp / "quirks.sav"
        sb3 = SaveBuilder()
        sb3.party_add("Chansey", 70, moves=["HyperBeam", "TailWhip", "None", "None"])
        sb3.data["party"][0]["status"] = {"Sleep": 6}
        sb3.party_add("Kangaskhan", 60, moves=["Tackle", "None", "None", "None"])
        sb3.data["party"][1]["pp"] = [0, 0, 0, 0]
        sb3.flag("EVENT_GOT_POKEDEX")
        sb3.give_item("X_ATTACK", 1)
        sb3.give_item("POKE_FLUTE", 1)
        sb3.position("PalletTown", 5, 6)
        sb3.write(snap3)

        g3 = Game(save_path=sav3, snapshot=snap3, seed=42)
        try:
            resume_reentry(g3)
            # 3a. Sleeping Tauros Lv70 vs Rattata Lv5: X Attack (+1 stage) -> PokeFlute wake -> HyperBeam OHKO (NO recharge!)
            assert g3.d.cmd(cmd="start_wild_battle", species="Rattata", level=5)["ok"]
            g3.wait("screen=battle", 600)
            st_b1, _ = _battle_wait_player_menu_or_end(g3)
            assert st_b1["battle_live"]["player_attack_stage"] == 0, st_b1["battle_live"]
            p0_status = str(g3.d.cmd(cmd="get_party")["data"][0]["status"])
            assert "Sleep" in p0_status, p0_status

            st_xatk, _ = _battle_use_bag_item(g3, "XAttack")
            assert st_xatk["battle_live"]["player_attack_stage"] == 1, st_xatk["battle_live"]
            assert not any(i["item"] == "XAttack" for i in st_xatk["battle_inventory"]), st_xatk["battle_inventory"]

            st_flute, _ = _battle_use_bag_item(g3, "PokeFlute")
            assert st_flute["battle_live"]["player"]["status"] == "None", st_flute["battle_live"]
            assert any(i["item"] == "PokeFlute" and i["qty"] == 1 for i in st_flute["battle_inventory"]), st_flute["battle_inventory"]

            # Hyper Beam OHKOs Lv5 Rattata -> Gen I skips recharge on KO and ends battle immediately!
            for _ in range(5):
                st_ko, saw_rech_ko = _battle_use_move(g3, 0)  # HyperBeam (retry if 10% miss)
                if st_ko["screen"] == "overworld":
                    assert not saw_rech_ko, "Gen I Hyper Beam KO must bypass recharge!"
                    break
            assert g3.st()["screen"] == "overworld", g3.st()
            assert bag_qty(g3, "XAttack") == 0 and bag_qty(g3, "PokeFlute") == 1

            # 3b. Hyper Beam against bulky Metapod Lv80 (Harden only, ~210 HP) -> survives -> MUST trigger NEEDS_TO_RECHARGE!
            assert g3.d.cmd(cmd="start_wild_battle", species="Metapod", level=80)["ok"]
            g3.wait("screen=battle", 600)
            _battle_wait_player_menu_or_end(g3)
            recharged = False
            for _ in range(5):
                enemy_hp_before = g3.st()["battle_live"]["enemy"]["hp"]
                st_hb, saw_rech = _battle_use_move(g3, 0)  # HyperBeam
                enemy_hp_after_hit = st_hb["battle_live"]["enemy"]["hp"]
                if enemy_hp_after_hit < enemy_hp_before:
                    assert saw_rech or st_hb["battle_live"]["player_recharging"], (
                        f"Surviving Hyper Beam must set NEEDS_TO_RECHARGE: {st_hb['battle_live']}"
                    )
                    hb_pp_before_recharge = st_hb["battle_live"]["player_pp"][0]
                    # Next turn: try selecting TailWhip (slot 1), forced recharge skips player's move & spends 0 PP!
                    st_after_rech, _ = _battle_use_move(g3, 1)
                    assert st_after_rech["battle_live"]["enemy"]["hp"] == enemy_hp_after_hit, (
                        f"Recharge turn must deal 0 player damage: before={enemy_hp_after_hit} after={st_after_rech['battle_live']['enemy']['hp']}"
                    )
                    assert st_after_rech["battle_live"]["player_pp"][0] == hb_pp_before_recharge, st_after_rech["battle_live"]
                    assert st_after_rech["battle_live"]["player_recharging"] is False, st_after_rech["battle_live"]
                    recharged = True
                    break
            assert recharged, "Hyper Beam never connected against Metapod across 5 attempts"
            for _ in range(8):
                if g3.st()["screen"] == "overworld":
                    break
                g3.d.drive(["down", "right"], frames=6)
                g3.tap("a", 12)
                _battle_wait_player_menu_or_end(g3)
            assert g3.st()["screen"] == "overworld", g3.st()

            # 3c. Switch lead to 0-PP Kangaskhan (slot 1) vs Magikarp Lv15 (Splash only) -> ForcedStruggle + recoil!
            lead_with(g3, "Kangaskhan")
            _close_bag_and_start(g3)
            p_lead = g3.d.cmd(cmd="get_party")["data"][0]
            assert p_lead["species"] == "Kangaskhan" and p_lead["pp"] == [0, 0, 0, 0], p_lead

            assert g3.d.cmd(cmd="start_wild_battle", species="Magikarp", level=15)["ok"]
            g3.wait("screen=battle", 600)
            st_m0, _ = _battle_wait_player_menu_or_end(g3)
            hp_before_struggle = st_m0["battle_live"]["player"]["hp"]
            magikarp_hp_before = st_m0["battle_live"]["enemy"]["hp"]
            # Press A on FIGHT -> must enter ForcedStruggle (NOT MoveSelect) and deal damage + recoil!
            g3.d.drive(["up", "left"], frames=6)
            g3.tap("a", 6)
            saw_move_select = g3.st().get("battle_phase") == "MoveSelect"
            assert not saw_move_select, f"0-PP FIGHT must skip MoveSelect into ForcedStruggle: {g3.st()}"
            st_after_struggle, _ = _battle_wait_player_menu_or_end(g3)
            if st_after_struggle["screen"] == "battle":
                assert st_after_struggle["battle_live"]["enemy"]["hp"] < magikarp_hp_before
                assert st_after_struggle["battle_live"]["player"]["hp"] < hp_before_struggle, "Struggle must inflict recoil"
                _battle_run(g3)
            else:
                # Magikarp Lv15 KO'd by Struggle; verify Kangaskhan took Struggle recoil in party HP!
                p0_after = g3.st()["party"][0]
                assert p0_after["hp"] < hp_before_struggle, f"Struggle must inflict recoil: {p0_after}"
            g3.evidence("s26-part3-xitem-flute-hyperbeam-struggle")
        finally:
            g3.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── Overworld hazards, mazes, Pokédex & TrainerCard suite (s27) ──────────
def _dex_move_cursor(g, target_dex_no):
    """Move Pokédex list cursor (1-based) to ``target_dex_no``."""
    for _ in range(40):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "pokedex" and menu["mode"] == "List", menu
        cur = menu["cursor"]
        if cur == target_dex_no:
            return menu
        if target_dex_no - cur >= 7:
            g.tap("right", 6)
        elif cur - target_dex_no >= 7:
            g.tap("left", 6)
        elif cur < target_dex_no:
            g.tap("down", 6)
        else:
            g.tap("up", 6)
    raise AssertionError(f"failed to move Pokédex cursor to {target_dex_no}: {g.st()['field_menu']}")


def s27_overworld_hazards_mazes_and_screens():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s27-ow-mazes-screens-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Overworld poison tick (4 steps) -> partial faint -> total party blackout ──
        snap1 = tmp / "poison_blackout.json"
        sav1 = tmp / "poison_blackout.sav"
        sb1 = SaveBuilder()
        sb1.party_add("Pikachu", 20, moves=["Thunderbolt", "None", "None", "None"])
        sb1.data["party"][0]["hp"] = 2
        sb1.data["party"][0]["status"] = "Poison"
        sb1.party_add("Rattata", 10, moves=["Tackle", "None", "None", "None"])
        sb1.data["party"][1]["hp"] = 1
        sb1.data["party"][1]["status"] = "Poison"
        sb1.money(3001)
        sb1.flag("EVENT_GOT_POKEDEX")
        sb1.last_blackout_map("ViridianCity")
        sb1.position("PalletTown", 5, 6)
        sb1.write(snap1)

        g1 = Game(save_path=sav1, snapshot=snap1, seed=42)
        try:
            resume_reentry(g1)
            # Walk 4 steps along PalletTown road (5,6) -> (7,6) -> (5,6):
            # Rattata drops 1 -> 0 HP ("RATTATA fainted!", status cleared), Pikachu drops 2 -> 1 HP!
            for target_x in (6, 7, 6, 5):
                g1.nav_to(target_x, 6, "PalletTown")
            assert g1.cutscene()
            st_mid = g1.st()
            assert st_mid["map_name"] == "PalletTown", st_mid["map_name"]
            assert st_mid["money"] == 3001, st_mid["money"]
            assert st_mid["party"][0]["hp"] == 1 and st_mid["party"][0]["status"] == "Poison", st_mid["party"]
            assert st_mid["party"][1]["hp"] == 0 and st_mid["party"][1]["status"] == "None", st_mid["party"]

            # Walk 4 more steps -> Pikachu drops 1 -> 0 HP -> full party blackout to ViridianCity!
            for d in ("right", "left", "right", "left"):
                g1.d.cmd(cmd="press_timeline", buttons=[d] * 6, advance=True)
                g1.step(20)
                if g1.st().get("dialogue_state") or g1.st().get("field_poison"):
                    break
            for _ in range(60):
                st_bo = g1.st()
                if (
                    st_bo["map_name"] == "ViridianCity"
                    and not st_bo.get("dialogue_state")
                    and not st_bo.get("field_poison")
                    and st_bo.get("warp_fade") == "Idle"
                ):
                    break
                g1.tap("a", 12)
            st_after_bo = g1.st()
            assert st_after_bo["map_name"] == "ViridianCity", st_after_bo
            assert st_after_bo["money"] == 1500, f"3001 // 2 must halve to 1500: {st_after_bo['money']}"
            for mon in st_after_bo["party"]:
                assert mon["hp"] == mon["max_hp"] and mon["status"] == "None", mon
            g1.evidence("s27-part1-field-poison-and-blackout")
        finally:
            g1.close()

        # ── Part 2: Spin tiles, Elevator floor menu (visual), Warp pads, Mansion secret switch ──
        snap2 = tmp / "mazes.json"
        sav2 = tmp / "mazes.sav"
        sb2 = SaveBuilder()
        sb2.party_add("Pikachu", 60, moves=["Thunderbolt", "None", "None", "None"])
        sb2.flag("EVENT_GOT_POKEDEX")
        sb2.give_item("LIFT_KEY", 1)
        sb2.position("RocketHideoutB2F", 18, 10)
        sb2.write(snap2)

        g2 = Game(save_path=sav2, snapshot=snap2, seed=42)
        try:
            resume_reentry(g2)
            # 2a. Step left from (18, 10) onto spinner (17, 10) -> auto-slides past (17, 10) without further input!
            assert (g2.st()["player_x"], g2.st()["player_y"]) == (18, 10)
            g2.d.cmd(cmd="press_timeline", buttons=["left"] * 6, advance=True)
            for _ in range(30):
                g2.step(10)
                if g2.st()["player_movement_state"] == "Idle":
                    break
            slid_pos = (g2.st()["player_x"], g2.st()["player_y"])
            assert slid_pos not in ((18, 10), (17, 10)), f"Spinner at (17,10) must slide player multi-tile: {slid_pos}"

            # 2b. RocketHideoutElevator floor menu visual check & B4F warp
            assert g2.d.cmd(cmd="warp", map="RocketHideoutB2F", x=24, y=18)["ok"]
            g2.wait("control_ready", 300)
            g2.nav_warp(24, 19, "RocketHideoutB2F", "RocketHideoutElevator", approach="down")
            img_elev_room = capture_frame(g2, shots / "elevator_1_room.png")
            g2.approach_object(1, 1, "RocketHideoutElevator")
            g2.tap("a", 16)
            for _ in range(30):
                st_el = g2.st()
                if st_el["screen"] == "elevator":
                    break
                if st_el.get("dialogue_state"):
                    g2.tap("a", 8)
                else:
                    g2.step(8)
            assert g2.st()["screen"] == "elevator", g2.st()
            img_elev_menu = capture_frame(g2, shots / "elevator_2_floor_menu.png")
            assert_regions_differ(
                img_elev_room, img_elev_menu, 8, 8, 112, 88, min_ratio=0.04,
                msg="Elevator floor selector must visually render over RocketHideoutElevator",
            )
            while g2.st()["field_menu"]["items"][g2.st()["field_menu"]["cursor"]] != "B4F":
                g2.tap("down", 8)
            g2.tap("a", 16)
            assert g2.cutscene()
            assert g2.pos()[0] == "RocketHideoutB4F", g2.pos()

            # 2c. SaffronGym warp pad (11, 15) -> (19, 17)
            assert g2.d.cmd(cmd="warp", map="SaffronGym", x=10, y=15)["ok"]
            g2.wait("control_ready", 300)
            teleport(g2, "SaffronGym", (11, 15), (19, 17))
            assert g2.pos() == ("SaffronGym", 19, 17), g2.pos()

            # 2d. PokemonMansion3F secret switch at (10, 5) toggles EVENT_MANSION_SWITCH_ON & mutates map_blocks!
            assert g2.d.cmd(cmd="warp", map="PokemonMansion3F", x=10, y=6)["ok"]
            g2.wait("control_ready", 300)
            blocks_before = list(g2.st()["map_blocks"])
            mansion_switch(g2, "PokemonMansion3F", 10, 5)
            blocks_after = list(g2.st()["map_blocks"])
            assert blocks_after != blocks_before, "Mansion switch must dynamically update secret door map_blocks!"
            g2.evidence("s27-part2-spinner-elevator-warppad-mansion")
        finally:
            g2.close()

        # ── Part 3: Pokédex (List / Seen-Only vs Owned Entry / Area habitat vs Unknown) & TrainerCard (0 vs 8 badges) ──
        snap3 = tmp / "dex_card0.json"
        sav3 = tmp / "dex_card0.sav"
        sb3 = SaveBuilder()
        sb3.party_add("Pidgey", 15, moves=["Gust", "None", "None", "None"])
        sb3.flag("EVENT_GOT_POKEDEX")
        sb3.badges(0)
        sb3.dex("Bulbasaur", seen=True, owned=False)   # #001 seen-only
        sb3.dex("Charmander", seen=True, owned=True)   # #004 owned, starter -> AREA UNKNOWN
        sb3.dex("Pidgey", seen=True, owned=True)       # #016 owned, wild routes -> blinking habitat nests
        sb3.position("PalletTown", 5, 6)
        sb3.write(snap3)

        def _wait_dex_ready(g):
            for _ in range(30):
                st = g.st()
                if st.get("field_flash") is None and not (st.get("audio_sfx") or {}).get("playing"):
                    return st
                g.step(6)
            return g.st()

        g3 = Game(save_path=sav3, snapshot=snap3, seed=42)
        try:
            resume_reentry(g3)
            open_start(g3, "Pokedex")
            _wait_dex_ready(g3)
            assert g3.st()["screen"] == "pokedex", g3.st()
            assert g3.st()["field_menu"]["mode"] == "List", g3.st()["field_menu"]
            img_dex_list = capture_frame(g3, shots / "dex_1_list.png")

            # #001 Bulbasaur (seen-only): SideMenu -> DATA -> Entry (1 page only, no flavor text)
            assert g3.st()["field_menu"]["cursor"] == 1 and not g3.st()["field_menu"]["is_owned"], g3.st()["field_menu"]
            g3.tap("a", 8)  # SideMenu (cursor 0 = DATA)
            assert g3.st()["field_menu"]["mode"] == "SideMenu", g3.st()["field_menu"]
            g3.tap("a", 10)  # Entry
            _wait_dex_ready(g3)
            assert g3.st()["field_menu"]["mode"] == "Entry", g3.st()["field_menu"]
            img_dex_seen_only = capture_frame(g3, shots / "dex_2_bulbasaur_seen_only.png")
            assert_regions_differ(
                img_dex_list, img_dex_seen_only, 0, 0, 160, 144, min_ratio=0.10,
                msg="Pokédex Entry view must visually replace List view",
            )
            g3.tap("b", 10)  # back to List
            assert g3.st()["field_menu"]["mode"] == "List", g3.st()["field_menu"]

            # #016 Pidgey (owned): Entry flavor text page flip + AREA habitat nests!
            _dex_move_cursor(g3, 16)
            assert g3.st()["field_menu"]["species"] == "Pidgey" and g3.st()["field_menu"]["is_owned"], g3.st()["field_menu"]
            g3.tap("a", 8)   # SideMenu
            g3.tap("a", 10)  # DATA -> Entry page 0
            _wait_dex_ready(g3)
            assert g3.st()["field_menu"]["mode"] == "Entry" and g3.st()["field_menu"]["entry_page"] == 0, g3.st()["field_menu"]
            img_dex_pidgey_p0 = capture_frame(g3, shots / "dex_3_pidgey_entry_p0.png")
            assert_regions_differ(
                img_dex_seen_only, img_dex_pidgey_p0, 0, 80, 160, 64, min_ratio=0.03,
                msg="Owned Pidgey entry must render bottom flavor text unlike seen-only Bulbasaur",
            )
            g3.tap("a", 8)   # flip to Entry page 1
            assert g3.st()["field_menu"]["entry_page"] == 1, g3.st()["field_menu"]
            for _ in range(8):
                if g3.st()["field_menu"]["mode"] == "List":
                    break
                g3.tap("a", 8)  # advance remaining flavor pages back to List
            assert g3.st()["field_menu"]["mode"] == "List", g3.st()["field_menu"]

            g3.tap("a", 8)     # SideMenu
            g3.tap("down", 6)  # CRY
            g3.tap("down", 6)  # AREA (side_menu_cursor == 2)
            assert g3.st()["field_menu"]["side_menu_cursor"] == 2, g3.st()["field_menu"]
            g3.tap("a", 10)    # Area!
            assert g3.st()["field_menu"]["mode"] == "Area", g3.st()["field_menu"]
            img_area_pidgey = capture_frame(g3, shots / "dex_4_pidgey_area.png")
            assert_regions_differ(
                img_dex_pidgey_p0, img_area_pidgey, 0, 0, 160, 144, min_ratio=0.10,
                msg="Pokédex AREA town map must visually replace Entry screen",
            )
            g3.tap("b", 10)  # back to List

            # #004 Charmander (starter -> AREA UNKNOWN): must visually differ from Pidgey's route nests!
            _dex_move_cursor(g3, 4)
            assert g3.st()["field_menu"]["species"] == "Charmander", g3.st()["field_menu"]
            g3.tap("a", 8)
            g3.tap("down", 6)
            g3.tap("down", 6)
            g3.tap("a", 10)
            assert g3.st()["field_menu"]["mode"] == "Area", g3.st()["field_menu"]
            img_area_charmander = capture_frame(g3, shots / "dex_5_charmander_area_unknown.png")
            assert_regions_differ(
                img_area_pidgey, img_area_charmander, 0, 0, 160, 144, min_ratio=0.02,
                msg="Charmander AREA UNKNOWN banner must visually differ from Pidgey's route nests",
            )
            g3.tap("b", 10)  # back to List
            _close_bag_and_start(g3)

            # TrainerCard with 0 badges
            open_start(g3, "TrainerInfo")
            _wait_dex_ready(g3)
            assert g3.st()["screen"] == "trainer-card" and g3.st()["field_menu"]["badges"] == 0, g3.st()
            img_card_0 = capture_frame(g3, shots / "card_0_badges.png")
            _close_bag_and_start(g3)
            g3.evidence("s27-part3a-pokedex-and-card0")
        finally:
            g3.close()

        # TrainerCard with all 8 badges (0xFF) -> badge grid (16, 88, 128, 48) must visually change!
        snap3b = tmp / "card8.json"
        sav3b = tmp / "card8.sav"
        sb3.badges(0xFF)
        sb3.write(snap3b)
        g3b = Game(save_path=sav3b, snapshot=snap3b, seed=42)
        try:
            resume_reentry(g3b)
            open_start(g3b, "TrainerInfo")
            _wait_dex_ready(g3b)
            assert g3b.st()["screen"] == "trainer-card" and g3b.st()["field_menu"]["badges"] == 255, g3b.st()
            img_card_8 = capture_frame(g3b, shots / "card_8_badges.png")
            assert_regions_differ(
                img_card_0, img_card_8, 16, 88, 128, 48, min_ratio=0.05,
                msg="8 Gym Badge icons must visually replace the numbered leader portraits on TrainerCard",
            )
            _close_bag_and_start(g3b)
            g3b.evidence("s27-part3b-card8")
        finally:
            g3b.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── Dual-process Link Cable Trade, Trade Evolution, and Colosseum Battle (s28) ──
def _free_tcp_port():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class _LinkGame(Game):
    """Spawns a headless pokered-app instance with --link-listen or --link-connect."""

    def __init__(self, save_path, snapshot, link_listen=None, link_connect=None, seed=42):
        from playthrough import DebugClient

        self.binary = BIN
        self.save_path = Path(save_path)
        self.persistent = False
        self.run_dir = Path(tempfile.mkdtemp(prefix="pokered-link-run-"))
        self.log = (self.run_dir / "stderr.log").open("wb")
        debug_port = _free_tcp_port()
        cmd = [str(self.binary)]
        if link_listen is not None:
            cmd += ["--link-listen", str(link_listen)]
        if link_connect is not None:
            cmd += ["--link-connect", str(link_connect)]
        cmd += [
            "run", "--headless", "--debug-port", str(debug_port),
            "--no-audio", "--save", str(self.save_path),
            "--seed", str(seed), "--snapshot", str(snapshot),
        ]
        self.proc = subprocess.Popen(
            cmd, cwd=str(ROOT), stdout=subprocess.DEVNULL, stderr=self.log,
        )
        try:
            self.d = DebugClient(debug_port)
        except BaseException:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
            self.log.close()
            shutil.rmtree(self.run_dir, ignore_errors=True)
            raise
        self.frame0 = None
        self.last_map = "PalletTown"
        self.observed_npcs = {}


def _link_step_both(host, guest, frames=10):
    host.step(frames)
    guest.step(frames)


def _link_enter_room(host, guest, room_index):
    """From ViridianPokecenter (11, 3), talk to Cable Club Receptionist on both
    sides, confirm save, and pick ``room_index`` (0=TradeCenter, 1=Colosseum)."""
    for _ in range(80):
        hs, gs = host.st(), guest.st()
        if hs["link"]["status"] == "connected" and gs["link"]["status"] == "connected":
            break
        _link_step_both(host, guest, 6)
    assert host.st()["link"]["status"] == "connected", host.st()["link"]
    assert guest.st()["link"]["status"] == "connected", guest.st()["link"]

    host.face("up")
    guest.face("up")
    host.tap("a", 12)
    guest.tap("a", 12)

    for _ in range(80):
        hp = host.st()["link"]["cable_phase"]
        gp = guest.st()["link"]["cable_phase"]
        if hp.startswith("ReceptionSave") and gp.startswith("ReceptionSave"):
            break
        if not hp.startswith("ReceptionSave"):
            host.d.drive(["a"], frames=10)
        else:
            host.step(10)
        if not gp.startswith("ReceptionSave"):
            guest.d.drive(["a"], frames=10)
        else:
            guest.step(10)
    assert host.st()["link"]["cable_phase"].startswith("ReceptionSave"), host.st()["link"]
    assert guest.st()["link"]["cable_phase"].startswith("ReceptionSave"), guest.st()["link"]

    # Confirm ReceptionSave -> ReceptionMenu (use d.drive single edge, NOT tap()!)
    host.d.drive(["a"], frames=8)
    guest.d.drive(["a"], frames=8)
    for _ in range(20):
        if (
            host.st()["link"]["cable_phase"].startswith("ReceptionMenu")
            and guest.st()["link"]["cable_phase"].startswith("ReceptionMenu")
        ):
            break
        _link_step_both(host, guest, 6)

    # Host picks room_index (0=TradeCenter, 1=Colosseum)
    for _ in range(room_index):
        host.d.drive(["down"], frames=6)
        guest.step(6)
    host.d.drive(["a"], frames=8)
    guest.step(8)

    target_map = "TradeCenter" if room_index == 0 else "Colosseum"
    for _ in range(80):
        hs, gs = host.st(), guest.st()
        if (
            hs["map_name"] == target_map
            and gs["map_name"] == target_map
            and hs["warp_fade"] == "Idle"
            and gs["warp_fade"] == "Idle"
        ):
            return
        _link_step_both(host, guest, 8)
    raise AssertionError(f"link pair did not enter {target_map}: host={host.pos()} guest={guest.pos()}")


def s28_link_cable_trade_and_battle():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s28-link-cable-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Trade Center exchange + Trade Evolution (Kadabra <-> Machoke -> Machamp & Alakazam) ──
        host_snap = tmp / "host_trade.json"
        host_sav = tmp / "host_trade.sav"
        sb_h = SaveBuilder()
        sb_h.player_name("RED").player_id(0x1111)
        sb_h.party_add("Kadabra", 30, moves=["Psybeam", "Confusion", "Disable", "None"])
        sb_h.dex("Kadabra", seen=True, owned=True)
        sb_h.flag("EVENT_GOT_POKEDEX")
        sb_h.position("ViridianPokecenter", 11, 3)
        sb_h.write(host_snap)

        guest_snap = tmp / "guest_trade.json"
        guest_sav = tmp / "guest_trade.sav"
        sb_g = SaveBuilder()
        sb_g.player_name("BLUE").player_id(0x2222)
        sb_g.party_add("Machoke", 30, moves=["KarateChop", "LowKick", "Leer", "None"])
        sb_g.dex("Machoke", seen=True, owned=True)
        sb_g.flag("EVENT_GOT_POKEDEX")
        sb_g.position("ViridianPokecenter", 11, 3)
        sb_g.write(guest_snap)

        link_port1 = _free_tcp_port()
        host = _LinkGame(host_sav, host_snap, link_listen=link_port1, seed=42)
        try:
            guest = _LinkGame(guest_sav, guest_snap, link_connect=f"127.0.0.1:{link_port1}", seed=43)
            try:
                resume_reentry(host)
                resume_reentry(guest)
                _link_enter_room(host, guest, room_index=0)
                assert host.pos() == ("TradeCenter", 3, 4), host.pos()
                assert guest.pos() == ("TradeCenter", 6, 4), guest.pos()
                img_trade_room = capture_frame(host, shots / "link_1_trade_room.png")

                # Both use the table Gameboy (Host faces Right, Guest faces Left)
                host.face("right")
                guest.face("left")
                host.tap("a", 12)
                guest.tap("a", 12)
                for _ in range(60):
                    hp = host.st()["link"]["cable_phase"]
                    gp = guest.st()["link"]["cable_phase"]
                    if hp == "TradeSelect" and gp == "TradeSelect":
                        break
                    if hp.startswith("JustAMoment"):
                        host.tap("a", 8)
                    else:
                        host.step(8)
                    if gp.startswith("JustAMoment"):
                        guest.tap("a", 8)
                    else:
                        guest.step(8)
                assert host.st()["link"]["cable_phase"] == "TradeSelect", host.st()["link"]
                assert guest.st()["link"]["cable_phase"] == "TradeSelect", guest.st()["link"]
                img_trade_select = capture_frame(host, shots / "link_2_trade_select.png")
                assert_regions_differ(
                    img_trade_room, img_trade_select, 0, 0, 160, 144, min_ratio=0.10,
                    msg="TradeSelect dual-party screen must visually replace TradeCenter room",
                )

                # Use d.drive (single clean edge!) inside modal Cable Club overlays on overworld!
                for g in (host, guest):
                    g.d.drive(["a"], frames=6)
                    g.d.drive(["right"], frames=6)
                    g.d.drive(["a"], frames=8)
                for _ in range(40):
                    if (
                        host.st()["link"]["cable_phase"].startswith("TradeConfirm")
                        and guest.st()["link"]["cable_phase"].startswith("TradeConfirm")
                    ):
                        break
                    _link_step_both(host, guest, 6)
                assert host.st()["link"]["cable_phase"].startswith("TradeConfirm"), host.st()["link"]
                assert guest.st()["link"]["cable_phase"].startswith("TradeConfirm"), guest.st()["link"]

                # Confirm YES -> TradeAnim -> Evolution (Machoke->Machamp & Kadabra->Alakazam) -> TradeCompleted -> TradeSelect!
                host.d.drive(["a"], frames=8)
                guest.d.drive(["a"], frames=8)
                saw_host_evo = False
                saw_guest_evo = False
                img_trade_evo = None
                for _ in range(400):
                    hs, gs = host.st(), guest.st()
                    h_evo = hs.get("evolution")
                    g_evo = gs.get("evolution")
                    if h_evo is not None:
                        saw_host_evo = True
                        if img_trade_evo is None and h_evo.get("phase") not in ("FadeOut", "FadeIn"):
                            img_trade_evo = capture_frame(host, shots / "link_2b_trade_evo.png")
                            assert_regions_differ(
                                img_trade_select, img_trade_evo, 0, 0, 160, 144, min_ratio=0.05,
                                msg="Trade evolution screen must visually replace TradeSelect",
                            )
                    if g_evo is not None:
                        saw_guest_evo = True
                    if (
                        saw_host_evo
                        and saw_guest_evo
                        and h_evo is None
                        and g_evo is None
                        and hs["link"]["cable_phase"] == "TradeSelect"
                        and gs["link"]["cable_phase"] == "TradeSelect"
                    ):
                        break
                    # During evolution, press A only when post-evolution dialogue waits; never press B!
                    for g, st, evo in ((host, hs, h_evo), (guest, gs, g_evo)):
                        if evo is not None and evo.get("phase") in ("EvolvedText", "Done"):
                            g.d.drive(["a"], frames=8)
                        elif st.get("dialogue_state"):
                            g.d.drive(["a"], frames=8)
                        else:
                            g.step(10)

                assert saw_host_evo and saw_guest_evo, (saw_host_evo, saw_guest_evo)
                assert host.st()["party"][0]["species"] == "Machamp", host.st()["party"]
                assert guest.st()["party"][0]["species"] == "Alakazam", guest.st()["party"]

                # Select CANCEL on both sides to exit TradeSelect cleanly back to InRoom
                host.d.drive(["down"], frames=6)
                guest.d.drive(["down"], frames=6)
                host.d.drive(["a"], frames=8)
                guest.d.drive(["a"], frames=8)
                for _ in range(40):
                    if host.st()["link"]["cable_phase"] == "InRoom" and guest.st()["link"]["cable_phase"] == "InRoom":
                        break
                    _link_step_both(host, guest, 6)
                host.evidence("s28-part1-host-machamp")
                guest.evidence("s28-part1-guest-alakazam")
            finally:
                guest.close()
        finally:
            host.close()

        # Verify separate-process CONTINUE loads Receptionist's saved ViridianPokecenter (11,3) AND post-trade Machamp!
        g_cont = Game(save_path=host_sav, seed=42)
        try:
            resume_reentry(g_cont)
            assert g_cont.pos() == ("ViridianPokecenter", 11, 3), g_cont.pos()
            assert g_cont.st()["party"][0]["species"] == "Machamp", g_cont.st()["party"]
            g_cont.evidence("s28-part1b-continue-machamp")
        finally:
            g_cont.close()

        # ── Part 2: Colosseum Link Battle (Host Zapdos Lv70 defeats Guest Magikarp Lv5) ──
        hb_snap = tmp / "host_battle.json"
        hb_sav = tmp / "host_battle.sav"
        sb_hb = SaveBuilder()
        sb_hb.player_name("RED").player_id(0x1111)
        sb_hb.party_add("Zapdos", 70, moves=["Thunderbolt", "DrillPeck", "None", "None"])
        sb_hb.flag("EVENT_GOT_POKEDEX")
        sb_hb.position("ViridianPokecenter", 11, 3)
        sb_hb.write(hb_snap)

        gb_snap = tmp / "guest_battle.json"
        gb_sav = tmp / "guest_battle.sav"
        sb_gb = SaveBuilder()
        sb_gb.player_name("BLUE").player_id(0x2222)
        sb_gb.party_add("Magikarp", 5, moves=["Splash", "None", "None", "None"])
        sb_gb.flag("EVENT_GOT_POKEDEX")
        sb_gb.position("ViridianPokecenter", 11, 3)
        sb_gb.write(gb_snap)

        link_port2 = _free_tcp_port()
        host_b = _LinkGame(hb_sav, hb_snap, link_listen=link_port2, seed=44)
        try:
            guest_b = _LinkGame(gb_sav, gb_snap, link_connect=f"127.0.0.1:{link_port2}", seed=45)
            try:
                resume_reentry(host_b)
                resume_reentry(guest_b)
                _link_enter_room(host_b, guest_b, room_index=1)  # 1 = Colosseum
                assert host_b.pos() == ("Colosseum", 3, 4), host_b.pos()
                assert guest_b.pos() == ("Colosseum", 6, 4), guest_b.pos()

                host_b.face("right")
                guest_b.face("left")
                host_b.tap("a", 12)
                guest_b.tap("a", 12)
                for _ in range(100):
                    hs, gs = host_b.st(), guest_b.st()
                    if hs["screen"] == "battle" and gs["screen"] == "battle":
                        break
                    for g, st in ((host_b, hs), (guest_b, gs)):
                        if st["link"]["cable_phase"].startswith("JustAMoment"):
                            g.d.drive(["a"], frames=8)
                        else:
                            g.step(8)
                assert host_b.st()["screen"] == "battle" and guest_b.st()["screen"] == "battle"

                # Advance both sides into PlayerMenu, capture visual frame, and execute synchronized turn!
                for _ in range(100):
                    hs, gs = host_b.st(), guest_b.st()
                    if hs.get("battle_phase") == "PlayerMenu" and gs.get("battle_phase") == "PlayerMenu":
                        break
                    for g, st in ((host_b, hs), (guest_b, gs)):
                        if st.get("battle_phase") == "PlayerMenu":
                            g.step(8)
                        else:
                            g.tap("a", 8)
                assert host_b.st()["battle_phase"] == "PlayerMenu"
                assert guest_b.st()["battle_phase"] == "PlayerMenu"
                img_colosseum_battle = capture_frame(host_b, shots / "link_3_colosseum_battle.png")
                assert_regions_differ(
                    img_trade_select, img_colosseum_battle, 0, 0, 160, 144, min_ratio=0.10,
                    msg="Colosseum link battle screen must visually render Zapdos vs Magikarp",
                )

                # Both choose FIGHT -> slot 0 (Thunderbolt vs Splash) -> Zapdos wins & both return to Colosseum!
                for g in (host_b, guest_b):
                    g.d.drive(["up", "left"], frames=6)
                    g.tap("a", 6)
                    g.tap("a", 8)
                for _ in range(140):
                    hs, gs = host_b.st(), guest_b.st()
                    if hs["screen"] == "overworld" and gs["screen"] == "overworld":
                        break
                    for g, st in ((host_b, hs), (guest_b, gs)):
                        if st["screen"] == "battle":
                            g.tap("a", 8)
                        else:
                            g.step(8)
                assert host_b.st()["screen"] == "overworld" and host_b.st()["map_name"] == "Colosseum"
                assert guest_b.st()["screen"] == "overworld" and guest_b.st()["map_name"] == "Colosseum"
                # Link battle heals both parties back on exit!
                assert guest_b.st()["party"][0]["hp"] == guest_b.st()["party"][0]["max_hp"]
                host_b.evidence("s28-part2-colosseum-battle")
            finally:
                guest_b.close()
        finally:
            host_b.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── Save overwrite confirmation, corrupted SRAM checksum & 4-button soft reset (s29) ──
def s29_save_guards_and_soft_reset():
    from playthrough import m02_oak_speech

    tmp = Path(tempfile.mkdtemp(prefix="pokered-s29-save-reset-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Different-player save overwrite guard (NO preserves bytes vs YES overwrites + CONTINUE) ──
        sav1 = tmp / "slot.sav"
        snap_blue = tmp / "blue.json"
        sb_blue = SaveBuilder()
        sb_blue.player_name("BLUE").player_id(0x1111)
        sb_blue.party_add("Squirtle", 12, moves=["Bubble", "Tackle", "None", "None"])
        sb_blue.money(7777)
        sb_blue.flag("EVENT_GOT_POKEDEX")
        sb_blue.position("PewterCity", 14, 26)
        sb_blue.write(snap_blue)

        # Write BLUE's authentic SRAM file through in-game START -> SAVE
        g_blue = Game(save_path=sav1, snapshot=snap_blue, seed=42)
        try:
            resume_reentry(g_blue)
            img_ow_before_save = capture_frame(g_blue, shots / "save_0_overworld.png")
            open_start(g_blue, "Save")
            for _ in range(20):
                if g_blue.st().get("field_flash") is None:
                    break
                g_blue.step(4)
            assert g_blue.st()["screen"] == "save", g_blue.st()
            assert g_blue.st()["field_menu"]["phase"] == "AskSave", g_blue.st()["field_menu"]
            img_save_ask = capture_frame(g_blue, shots / "save_1_ask.png")
            assert_regions_differ(
                img_ow_before_save, img_save_ask, 0, 0, 160, 144, min_ratio=0.10,
                msg="SaveMenu AskSave screen must visually replace Overworld",
            )
            g_blue.d.drive(["a"], frames=8)
            img_saving_seen = None
            for _ in range(50):
                st = g_blue.st()
                if img_saving_seen is None and st["screen"] == "save" and st["field_menu"]["phase"] != "AskSave":
                    img_saving_seen = capture_frame(g_blue, shots / "save_1b_saving.png")
                if st["screen"] != "save":
                    break
                g_blue.step(8)
            assert img_saving_seen is not None, "Saving/SaveComplete phase must render"
            assert_regions_differ(
                img_save_ask, img_saving_seen, 0, 80, 160, 64, min_ratio=0.02,
                msg="Saving/SaveComplete status box must visually replace AskSave YES/NO prompt",
            )
            _close_bag_and_start(g_blue)
        finally:
            g_blue.close()

        blue_sram_bytes = sav1.read_bytes()
        assert len(blue_sram_bytes) == 32768, len(blue_sram_bytes)

        def _boot_to_main_menu(g):
            g.wait("screen=language-select", 1800)
            for _ in range(40):
                g.tap("a", 30)
                if g.d.cmd(cmd="wait_until", condition="screen=title", max_frames=120)["data"]["reached"]:
                    break
            for _ in range(30):
                g.d.drive(["a"], frames=10)
                if g.st()["screen"] == "main-menu":
                    g.step(25)  # let MENU_INIT_DELAY_FRAMES (20) finish before sending menu keys!
                    return
            raise AssertionError(f"never reached main-menu: {g.st()}")

        # Boot NEW GAME on the same sav1 (so disk summary has BLUE 0x1111 while session rolls RED != 0x1111!)
        g_red = Game(save_path=sav1, seed=99)
        try:
            _boot_to_main_menu(g_red)
            # Cursor 0 is CONTINUE (BLUE's save exists!); move down to NEW GAME (1) and press A
            g_red.d.drive(["down"], frames=8)
            for _ in range(20):
                g_red.d.drive(["a"], frames=20)
                if g_red.st()["screen"] == "oak":
                    break
            g_red.wait("screen=oak", 600)
            m02_oak_speech(g_red)
            assert g_red.st()["player_name"] == "RED" and g_red.pos()[0] == "RedsHouse2F"

            # 1a. Attempt SAVE -> AskSave (YES) -> ConfirmOverwrite (NO): sav1 bytes MUST stay untouched!
            open_start(g_red, "Save")
            for _ in range(20):
                if g_red.st().get("field_flash") is None:
                    break
                g_red.step(4)
            sm = g_red.st()["field_menu"]
            assert sm["has_previous_save"] is True and sm["is_different_player"] is True, sm
            assert sm["phase"] == "AskSave", sm
            g_red.d.drive(["a"], frames=8)  # YES on AskSave -> ConfirmOverwrite!
            assert g_red.st()["field_menu"]["phase"] == "ConfirmOverwrite", g_red.st()["field_menu"]
            g_red.d.drive(["down"], frames=6)  # NO on ConfirmOverwrite
            g_red.d.drive(["a"], frames=10)
            _close_bag_and_start(g_red)
            assert sav1.read_bytes() == blue_sram_bytes, "Declining ConfirmOverwrite must leave SRAM byte-for-byte intact!"

            # 1b. Attempt SAVE -> AskSave (YES) -> ConfirmOverwrite (YES): overwrites sav1 with RED!
            open_start(g_red, "Save")
            for _ in range(20):
                if g_red.st().get("field_flash") is None:
                    break
                g_red.step(4)
            g_red.d.drive(["a"], frames=8)  # YES on AskSave
            assert g_red.st()["field_menu"]["phase"] == "ConfirmOverwrite", g_red.st()["field_menu"]
            g_red.d.drive(["a"], frames=8)  # YES on ConfirmOverwrite!
            for _ in range(50):
                if g_red.st()["screen"] != "save":
                    break
                g_red.step(8)
            _close_bag_and_start(g_red)
            assert sav1.read_bytes() != blue_sram_bytes, "Confirming overwrite must write RED's SRAM!"
            g_red.evidence("s29-part1-overwrite-confirmed")
        finally:
            g_red.close()

        # Verify independent-process CONTINUE now loads RED in RedsHouse2F (3,6)!
        g_verify = Game(save_path=sav1, seed=42)
        try:
            resume_reentry(g_verify)
            assert g_verify.st()["player_name"] == "RED", g_verify.st()["player_name"]
            assert g_verify.pos() == ("RedsHouse2F", 3, 6), g_verify.pos()
            assert g_verify.st()["money"] == 3000, g_verify.st()["money"]
        finally:
            g_verify.close()

        # ── Part 2: Corrupted Bank-1 SRAM checksum rejected cleanly (no crash, no CONTINUE) ──
        corrupt_sav = tmp / "corrupt.sav"
        corrupt_buf = bytearray(blue_sram_bytes)
        corrupt_buf[0x2598] ^= 0xFF  # flip sPlayerName byte inside Bank-1 checksummed region!
        corrupt_sav.write_bytes(corrupt_buf)

        g_corrupt = Game(save_path=corrupt_sav, seed=42)
        try:
            _boot_to_main_menu(g_corrupt)
            img_corrupt_menu = capture_frame(g_corrupt, shots / "save_2_corrupt_main_menu.png")
            # With corrupted checksum rejected, cursor 0 is NEW GAME (NOT CONTINUE) -> pressing A enters OakSpeech!
            for _ in range(20):
                g_corrupt.d.drive(["a"], frames=20)
                if g_corrupt.st()["screen"] == "oak":
                    break
            assert g_corrupt.st()["screen"] == "oak", (
                f"Corrupted SRAM must omit CONTINUE so cursor 0 enters oak, got: {g_corrupt.st()['screen']}"
            )
            g_corrupt.evidence("s29-part2-corrupt-checksum-rejected")
        finally:
            g_corrupt.close()

        # ── Part 3: 4-button soft reset ("a+b+start+select" x 20 frames) resets to TitleScreen & preserves SRAM ──
        g_reset = Game(save_path=sav1, seed=42)
        try:
            resume_reentry(g_reset)
            assert g_reset.pos() == ("RedsHouse2F", 3, 6)
            # Walk away without saving so we verify soft-reset discards unsaved RAM while keeping SRAM!
            g_reset.nav_to(5, 6, "RedsHouse2F")
            assert g_reset.pos() == ("RedsHouse2F", 5, 6)
            img_before_reset = capture_frame(g_reset, shots / "reset_1_overworld.png")

            r_chord = g_reset.d.cmd(
                cmd="press_timeline",
                buttons=["a+b+start+select"] * 20,
                advance=True,
            )
            assert r_chord["ok"], r_chord
            g_reset.step(10)
            st_after_reset = g_reset.st()
            assert st_after_reset["screen"] in ("title", "game-freak-splash", "copyright-splash"), st_after_reset["screen"]
            img_after_reset = capture_frame(g_reset, shots / "reset_2_title.png")
            assert_regions_differ(
                img_before_reset, img_after_reset, 0, 0, 160, 144, min_ratio=0.10,
                msg="4-button soft reset must visually exit Overworld back to TitleScreen",
            )
            assert_regions_differ(
                img_corrupt_menu, img_after_reset, 0, 0, 160, 144, min_ratio=0.05,
                msg="TitleScreen must visually differ from MainMenu",
            )

            # Re-enter CONTINUE in the same soft-reset session -> position snaps back to saved (3, 6)!
            resume_reentry(g_reset)
            assert g_reset.pos() == ("RedsHouse2F", 3, 6), g_reset.pos()
            g_reset.evidence("s29-part3-soft-reset-and-continue")
        finally:
            g_reset.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
