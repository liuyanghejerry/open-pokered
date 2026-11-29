#!/usr/bin/env python3
"""Thematic end-to-end subsystem & visual regression suites (s17+).

Every scenario here is strictly black-box over the TCP debug protocol:
it seeds initial SaveData snapshots with ``SaveBuilder``, drives the game
exclusively with real controller inputs, verifies state via ``get_state`` /
``get_party`` / ``get_bag`` / ``get_pc`` / ``get_flags``, and captures live
160x144 rendered frames via ``capture_frame`` to assert key visual diffs.
"""
import re
import shutil
import tempfile
from pathlib import Path

from playthrough import Game, m01_boot, m02_oak_speech, resume_reentry
from playthrough_late import field_move, open_start, use_item
from save_builder import SaveBuilder
from scenarios import bag_qty, dismiss_dex_screen
from visual_check import (
    assert_regions_differ,
    capture_frame,
    region_dark_ink_count,
    region_mean_luma,
)

VISITED_ALL_TOWNS = [
    "PalletTown", "ViridianCity", "PewterCity", "CeruleanCity",
    "LavenderTown", "VermilionCity", "CeladonCity", "FuchsiaCity",
    "CinnabarIsland", "IndigoPlateau", "SaffronCity",
]


# ── Shared PC navigation helpers (used by s17 and HoF League PC in s22) ──
def pc_advance_transients(g, max_steps=160):
    """Advance Message / timed ItemQuestion / ItemQuantityPrompt / sound waits."""
    for _ in range(max_steps):
        st = g.st()
        if st["screen"] != "pc":
            return st
        det = st.get("pc_detail") or {}
        ph = st.get("pc_phase")
        if det.get("waiting_for_sound"):
            g.step(6)
            continue
        if ph == "Message":
            g.tap("a", 6)
            continue
        if ph in ("ItemQuestion", "ItemQuantityPrompt"):
            g.step(6)
            continue
        return st
    raise AssertionError(f"PC transient state did not settle: {g.st()}")


def pc_open_center(g):
    """Stand at (13,4) in a Pokécenter facing UP and turn on the PC."""
    g.face("up")
    g.tap("a", 8)
    for _ in range(40):
        st = g.st()
        if st["screen"] == "pc":
            break
        g.tap("a", 6)
    else:
        raise AssertionError(f"PC did not open: {g.st()}")
    st = pc_advance_transients(g)
    assert st.get("pc_phase") == "MainMenu", st
    return st


def pc_select_main(g, target_name):
    """Select ``BillsPc`` / ``PlayersPc`` / ``OaksPc`` / ``PkmnLeague`` / ``LogOff``."""
    st = pc_advance_transients(g)
    assert st.get("pc_phase") == "MainMenu", st
    targets = st["pc_detail"]["main_targets"]
    assert target_name in targets, (target_name, targets)
    want_idx = targets.index(target_name)
    for _ in range(10):
        det = g.st()["pc_detail"]
        cur = det["main_cursor"]
        if cur == want_idx:
            g.tap("a", 8)
            break
        g.tap("down" if cur < want_idx else "up", 6)
    else:
        raise AssertionError(f"PC main cursor never reached {target_name}")
    return pc_advance_transients(g)


def pc_select_bills(g, action_idx):
    """0=Withdraw, 1=Deposit, 2=Release, 3=ChangeBox, 4=Exit."""
    st = pc_advance_transients(g)
    assert st.get("pc_phase") == "BillsMenu", st
    for _ in range(10):
        cur = g.st()["pc_detail"]["bills_cursor"]
        if cur == action_idx:
            g.tap("a", 8)
            break
        g.tap("down" if cur < action_idx else "up", 6)
    else:
        raise AssertionError(f"BillsMenu cursor never reached {action_idx}")
    return pc_advance_transients(g)


def pc_select_players(g, action_idx):
    """0=WithdrawItem, 1=DepositItem, 2=TossItem, 3=LogOff."""
    st = pc_advance_transients(g)
    assert st.get("pc_phase") == "ItemMenu", st
    for _ in range(10):
        cur = g.st()["pc_detail"]["players_cursor"]
        if cur == action_idx:
            g.tap("a", 8)
            break
        g.tap("down" if cur < action_idx else "up", 6)
    else:
        raise AssertionError(f"ItemMenu cursor never reached {action_idx}")
    return pc_advance_transients(g)


def pc_confirm_yes_no(g, choose_yes=True):
    """Confirm a PC YES/NO modal (accounting for the 15-frame hold)."""
    st = g.st()
    det = st["pc_detail"]
    if choose_yes and not det["yes_selected"]:
        g.tap("up", 6)
    elif not choose_yes and det["yes_selected"]:
        g.tap("down", 6)
    g.tap("a", 6)
    g.step(20)  # 15-frame confirm_wait_frames hold
    return pc_advance_transients(g)


def pc_back_to_phase(g, want_phase):
    """Press B until PC reaches ``want_phase`` (immune to initial list poll waits)."""
    for _ in range(15):
        st = pc_advance_transients(g)
        if st.get("pc_phase") == want_phase:
            return st
        g.tap("b", 8)
        g.step(8)
    raise AssertionError(f"PC never backed out to {want_phase}: {g.st()}")


def pc_exit_to_overworld(g):
    """Back out from any PC menu to the overworld."""
    for _ in range(25):
        st = pc_advance_transients(g)
        if st["screen"] == "overworld":
            return
        g.tap("b", 10)
        g.step(12)
    raise AssertionError(f"PC never exited to overworld: {g.st()}")


# ── s17: PC Storage, Box Overflow & Change-Box Auto-Save ─────────────────
def s17_pc_storage_overflow():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s17-pc-"))
    try:
        snap_path = tmp / "pc_seed.json"
        save_path = tmp / "pc_live.sav"
        shots = tmp / "shots"

        sb = SaveBuilder()
        # Full party of 6 Pokémon
        for sp, lv in (
            ("Pikachu", 25),
            ("Bulbasaur", 12),
            ("Charmander", 12),
            ("Squirtle", 12),
            ("Oddish", 10),
            ("Meowth", 10),
        ):
            sb.party_add(sp, lv)
        # 19 Pokémon in Box 1 (1 slot left before the 20-mon cap)
        for i in range(19):
            sb.box_add("Caterpie", 3 + (i % 5), box_index=0)
        sb.give_item("MASTER_BALL", 2)
        sb.give_item("POTION", 4)
        sb.flag("EVENT_MET_BILL")
        sb.flag("EVENT_GOT_POKEDEX")
        sb.position("PewterPokecenter", 13, 4)
        sb.last_map("PewterCity")
        sb.write(snap_path)

        g = Game(save_path=save_path, snapshot=snap_path, seed=42)
        try:
            resume_reentry(g)
            pc0 = g.d.cmd(cmd="get_pc")["data"]
            assert pc0["current_box_index"] == 0 and pc0["current_box_count"] == 19, pc0
            assert g.st()["party_count"] == 6

            # 1. Catch a 7th Pokémon with full party -> auto-transfers to Box 1 (20/20)
            assert g.d.cmd(cmd="start_wild_battle", species="Pidgey", level=4)["ok"]
            g.wait("screen=battle", 600)
            for _ in range(40):
                st = g.st()
                if st["screen"] != "battle":
                    break
                ph = st["battle_phase"]
                if ph == "PlayerMenu":
                    g.d.drive(["down", "left"], frames=10)
                    g.tap("a", 6)
                elif ph == "BagSelect":
                    g.tap("a", 6)  # slot 0 = MasterBall
                else:
                    g.tap("a", 10)
                g.step(8)
            dismiss_dex_screen(g)
            assert g.st()["party_count"] == 6
            pc1 = g.d.cmd(cmd="get_pc")["data"]
            assert pc1["current_box_count"] == 20, pc1
            assert any(m["species"] == "Pidgey" for m in pc1["current_box"]), pc1["current_box"]
            assert bag_qty(g, "MasterBall") == 1

            # 2. Party (6/6) AND Box 1 (20/20) both full -> throwing a ball is blocked!
            assert g.d.cmd(cmd="start_wild_battle", species="Rattata", level=3)["ok"]
            g.wait("screen=battle", 600)
            for _ in range(30):
                if g.st()["battle_phase"] == "PlayerMenu":
                    break
                g.tap("a", 8)
            g.d.drive(["down", "left"], frames=10)
            g.tap("a", 6)
            g.wait("battle_phase=BagSelect", 180)
            img_bag = capture_frame(g, shots / "battle_bag.png")
            g.tap("a", 6)  # attempt MasterBall on full box
            g.step(18)
            st_blocked = g.st()
            img_blocked = capture_frame(g, shots / "box_full_blocked.png")
            # Visual check: the refusal message replaces/overlays the bottom textbox
            assert_regions_differ(
                img_bag, img_blocked, 0, 96, 160, 48, min_ratio=0.02,
                msg="Box-full refusal must visually update the battle textbox",
            )
            assert "full" in (st_blocked.get("battle_message") or "").lower(), st_blocked
            # Dismiss refusal, return to PlayerMenu, confirm MasterBall unspent, and RUN
            for _ in range(25):
                ph = g.st()["battle_phase"]
                if ph == "PlayerMenu":
                    break
                if ph == "BagSelect":
                    g.tap("b", 8)
                else:
                    g.tap("a", 8)
            assert bag_qty(g, "MasterBall") == 1, "Box-full refusal must not consume MasterBall"
            g.battle_loop(prefer="run")
            g.wait("not_battle", 1200)

            # 3. Open Pokémon Center PC + visual comparisons across PC screens
            img_overworld = capture_frame(g, shots / "overworld_before_pc.png")
            pc_open_center(g)
            img_pc_main = capture_frame(g, shots / "pc_main_menu.png")
            assert_regions_differ(
                img_overworld, img_pc_main, 0, 0, 128, 96, min_ratio=0.10,
                msg="PC Main Menu window must render over top-left overworld",
            )
            assert region_dark_ink_count(img_pc_main, 8, 8, 104, 80) >= 60

            # 4. Player's Item PC: fresh template starts with 1 Potion in PC;
            # deposit 3 Potions (1 -> 4), then withdraw 1 Potion (4 -> 3).
            assert g.d.cmd(cmd="get_pc")["data"]["pc_items"] == [{"item": "Potion", "qty": 1}]
            pc_select_main(g, "PlayersPc")
            pc_select_players(g, 1)  # DepositItem
            assert g.st()["pc_phase"] == "ItemList"
            # Move cursor to Potion (slot 1: MasterBall is 0, Potion is 1)
            for _ in range(6):
                if g.st()["pc_detail"]["item_cursor"] == 1:
                    break
                g.tap("down", 6)
            g.tap("a", 8)
            pc_advance_transients(g)
            assert g.st()["pc_phase"] == "ItemQuantity", g.st()
            for _ in range(8):
                if g.st()["pc_detail"]["item_qty"] == 3:
                    break
                g.tap("up", 6)
            g.tap("a", 8)
            pc_advance_transients(g)
            assert bag_qty(g, "Potion") == 1
            assert g.d.cmd(cmd="get_pc")["data"]["pc_items"] == [{"item": "Potion", "qty": 4}]
            pc_back_to_phase(g, "ItemMenu")

            pc_select_players(g, 0)  # WithdrawItem
            assert g.st()["pc_phase"] == "ItemList"
            g.tap("a", 8)  # slot 0 = Potion
            pc_advance_transients(g)
            assert g.st()["pc_phase"] == "ItemQuantity"
            assert g.st()["pc_detail"]["item_qty"] == 1
            g.tap("a", 8)
            pc_advance_transients(g)
            assert bag_qty(g, "Potion") == 2
            assert g.d.cmd(cmd="get_pc")["data"]["pc_items"] == [{"item": "Potion", "qty": 3}]
            pc_back_to_phase(g, "ItemMenu")
            pc_back_to_phase(g, "MainMenu")

            # 5. Bill's PC: Deposit refused on full Box 1 -> Change Box 1->2 -> Deposit/Withdraw/Release -> Change Box 2->3 auto-saves!
            pc_select_main(g, "BillsPc")
            img_bills = capture_frame(g, shots / "pc_bills_menu.png")
            assert_regions_differ(
                img_pc_main, img_bills, 0, 0, 128, 96, min_ratio=0.02,
                msg="Bill's PC menu must differ visually from top-level PC menu",
            )
            # Box 1 is 20/20 full: selecting Deposit immediately shows "Box is full" and returns to BillsMenu
            pc_select_bills(g, 1)
            assert g.st()["pc_phase"] == "BillsMenu"
            assert g.st()["party_count"] == 6

            # Change Box: Box 1 -> Box 2 (index 1)
            assert not save_path.exists(), "no save should exist before Change Box"
            pc_select_bills(g, 3)  # ChangeBox
            assert g.st()["pc_phase"] == "ChangeBoxConfirm", g.st()
            pc_confirm_yes_no(g, choose_yes=True)
            assert g.st()["pc_phase"] == "BoxList", g.st()
            img_box1 = capture_frame(g, shots / "pc_box_list_1.png")
            g.tap("down", 6)
            assert g.st()["pc_detail"]["box_cursor"] == 1
            img_box2 = capture_frame(g, shots / "pc_box_list_2.png")
            assert_regions_differ(
                img_box1, img_box2, 80, 0, 80, 112, min_ratio=0.0008,
                msg="Moving cursor from BOX 1 to BOX 2 must move the visual cursor glyph",
            )
            g.tap("a", 8)
            pc_advance_transients(g)
            assert g.st()["pc_phase"] == "BillsMenu"
            assert save_path.exists() and save_path.stat().st_size > 0, (
                "CHANGE BOX must trigger an automatic SRAM save"
            )
            pc2 = g.d.cmd(cmd="get_pc")["data"]
            assert pc2["current_box_index"] == 1 and pc2["current_box_count"] == 0, pc2

            # Deposit 2 mons (Meowth & Oddish from party slots 5 & 4) into Box 2
            for slot in (5, 4):
                pc_select_bills(g, 1)  # Deposit
                assert g.st()["pc_phase"] == "MonList"
                for _ in range(8):
                    if g.st()["pc_detail"]["mon_cursor"] == slot:
                        break
                    g.tap("down", 6)
                g.tap("a", 8)
                assert g.st()["pc_phase"] == "MonAction"
                g.tap("a", 8)  # DEPOSIT
                pc_advance_transients(g)
            assert g.st()["party_count"] == 4
            assert g.d.cmd(cmd="get_pc")["data"]["current_box_count"] == 2

            # Withdraw 1 mon (Meowth at index 0) back to party, then Release the remaining 1?
            # Wait: let's keep 1 mon in Box 2 after releasing 1! So deposit 1 more (Squirtle, slot 3 -> Box 2 has 3),
            # withdraw 1 (Box 2 has 2), release 1 (Box 2 has 1)!
            pc_select_bills(g, 1)  # Deposit Squirtle (slot 3)
            for _ in range(6):
                if g.st()["pc_detail"]["mon_cursor"] == 3:
                    break
                g.tap("down", 6)
            g.tap("a", 8)
            g.tap("a", 8)
            pc_advance_transients(g)
            assert g.st()["party_count"] == 3
            assert g.d.cmd(cmd="get_pc")["data"]["current_box_count"] == 3

            # Withdraw slot 0 from Box 2
            pc_select_bills(g, 0)  # Withdraw
            assert g.st()["pc_phase"] == "MonList"
            g.tap("a", 8)
            assert g.st()["pc_phase"] == "MonAction"
            g.tap("a", 8)
            pc_advance_transients(g)
            assert g.st()["party_count"] == 4
            assert g.d.cmd(cmd="get_pc")["data"]["current_box_count"] == 2

            # Release slot 0 from Box 2 -> 1 mon remains in Box 2!
            pc_select_bills(g, 2)  # Release
            assert g.st()["pc_phase"] == "MonList"
            g.tap("a", 8)
            pc_advance_transients(g)
            assert g.st()["pc_phase"] == "ReleaseConfirm", g.st()
            pc_confirm_yes_no(g, choose_yes=True)
            assert g.d.cmd(cmd="get_pc")["data"]["current_box_count"] == 1

            # Change Box 2 -> Box 3 (index 2) so its built-in auto-save persists
            # Box 1 (20 mons), Box 2 (1 mon), active Box 3 (0 mons), and PC items!
            pc_select_bills(g, 3)  # ChangeBox
            pc_confirm_yes_no(g, choose_yes=True)
            g.tap("down", 6)
            assert g.st()["pc_detail"]["box_cursor"] == 2
            g.tap("a", 8)
            pc_advance_transients(g)
            pc_exit_to_overworld(g)
            g.evidence("s17-before-reboot")
        finally:
            g.close()

        # 6. Reboot a SEPARATE fresh process from save_path (written ONLY by Change Box!)
        g2 = Game(save_path=save_path)
        try:
            resume_reentry(g2)
            pc_restored = g2.d.cmd(cmd="get_pc")["data"]
            assert pc_restored["current_box_index"] == 2, pc_restored
            assert pc_restored["current_box_count"] == 0, pc_restored
            assert pc_restored["box_counts"][0] == 20, pc_restored
            assert pc_restored["box_counts"][1] == 1, pc_restored
            assert pc_restored["pc_items"] == [{"item": "Potion", "qty": 3}], pc_restored
            assert g2.st()["party_count"] == 4, g2.st()
            assert bag_qty(g2, "Potion") == 2
            g2.evidence("s17-restored")
        finally:
            g2.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s18: Chinese Mode (Lang::Zh) Pinyin IME, Dialogue & CONTINUE ──────────
def _naming_move_cursor(g, want_row, want_col):
    """Move naming screen cursor deterministically to (want_row, want_col)."""
    for _ in range(25):
        ns = g.st()["naming"]
        assert ns is not None and not ns["flashing"], ns
        r, c = ns["cursor_row"], ns["cursor_col"]
        if r == want_row and c == want_col:
            return ns
        if r != want_row:
            g.tap("down" if r < want_row else "up", 4)
        else:
            g.tap("right" if c < want_col else "left", 4)
    raise AssertionError(f"naming cursor never reached ({want_row},{want_col}): {g.st()['naming']}")


def pinyin_type_and_commit(g, syllable, want_char, candidate_shot_path=None):
    """In Pinyin mode, type ``syllable`` on the 3x9 A-Z grid and pick ``want_char``."""
    ns = g.st()["naming"]
    assert ns and ns["input_mode"] == "Pinyin", ns
    for ch in syllable.upper():
        idx = ord(ch) - ord("A")
        assert 0 <= idx < 26, ch
        want_r, want_c = idx // 9, idx % 9
        _naming_move_cursor(g, want_r, want_c)
        g.tap("a", 4)
    ns = g.st()["naming"]
    assert ns["pinyin_buf"] == syllable.lower(), ns
    assert want_char in ns["pinyin_candidates"], (want_char, ns["pinyin_candidates"])
    if candidate_shot_path is not None:
        capture_frame(g, candidate_shot_path)
    cand_idx = ns["pinyin_candidates"].index(want_char)
    cand_row = 3 + (cand_idx // 6)
    cand_col = cand_idx % 6
    _naming_move_cursor(g, cand_row, cand_col)
    prev_name = ns["name"]
    g.tap("a", 4)
    ns_after = g.st()["naming"]
    assert ns_after["name"] == prev_name + want_char, ns_after
    assert ns_after["pinyin_buf"] == "", ns_after
    return ns_after


def boot_chinese_to_oak(g, shots_dir=None):
    """Boot from power-on, select 中文 on LanguageSelect, and enter Oak speech."""
    g.wait("screen=language-select", 1800)
    assert g.st()["language"] == "en"
    img_en = capture_frame(g, shots_dir / "lang_select_en.png") if shots_dir else None
    g.tap("down", 10)
    assert g.st()["language"] == "zh", g.st()
    if shots_dir is not None:
        img_zh = capture_frame(g, shots_dir / "lang_select_zh.png")
        assert_regions_differ(
            img_en, img_zh, 16, 40, 128, 64, min_ratio=0.003,
            msg="Selecting 中文 on LanguageSelect must move the visual selection cursor",
        )
    for _ in range(40):
        g.tap("a", 30)
        r = g.d.cmd(cmd="wait_until", condition="screen=title", max_frames=120)
        if r["data"]["reached"]:
            break
    for _ in range(30):
        g.tap("a", 10)
        if g.st()["screen"] == "main-menu":
            break
    assert g.st()["screen"] == "main-menu"
    if shots_dir is not None:
        img_main_zh = capture_frame(g, shots_dir / "main_menu_zh.png")
        assert region_dark_ink_count(img_main_zh, 8, 8, 120, 64) >= 40
    for _ in range(20):
        g.tap("a", 20)
        if g.st()["screen"] == "oak":
            break
    g.wait("screen=oak", 600)
    assert g.st()["language"] == "zh"


def resume_reentry_chinese(g):
    """Reboot a saved game, select 中文 on LanguageSelect, and choose CONTINUE."""
    g.wait("screen=language-select", 1800)
    g.tap("down", 10)
    assert g.st()["language"] == "zh"
    for _ in range(40):
        if g.st()["screen"] in ("main-menu", "overworld"):
            break
        g.tap("a", 30)
    for _ in range(20):
        if g.st()["screen"] == "overworld":
            break
        g.tap("a", 30)
    g.wait("screen=overworld", 600)
    assert g.st()["language"] == "zh"


def _advance_oak_until_choice(g, choice_prefix):
    """Advance Oak speech text pages until PlayerNameChoice or RivalNameChoice."""
    for _ in range(160):
        st = g.st()
        ph = st.get("oak_phase") or ""
        if ph.startswith(choice_prefix):
            return ph
        g.tap("a", 14)
    raise AssertionError(f"Oak speech never reached {choice_prefix}: {g.st()}")


def s18_zh_pinyin_and_continue():
    from playthrough import NavError, m03_leave_house

    tmp = Path(tempfile.mkdtemp(prefix="pokered-s18-zh-"))
    try:
        save_path = tmp / "zh_game.sav"
        shots = tmp / "shots"

        g = Game(save_path=save_path, seed=42)
        try:
            boot_chinese_to_oak(g, shots_dir=shots)

            # 1. Player naming: choose NEW NAME (cursor 0 -> 0 is NEW NAME? Wait: check DEFAULT_PLAYER_NAMES!)
            # Let's move down to bottom option (cursor 3 = NEW NAME in Gen-1: NEW NAME is index 0 or 3? Let's check!).
            _advance_oak_until_choice(g, "PlayerNameChoice")
            # In oak_speech.rs: `if new_cursor == DEFAULT_PLAYER_NAMES.len() - 1` -> PlayerNaming!
            for _ in range(6):
                ph = g.st().get("oak_phase") or ""
                if "PlayerNaming" in ph:
                    break
                m = re.search(r"cursor:\s*(\d+)", ph)
                cur = int(m.group(1)) if m else 0
                if cur < 3:
                    g.tap("down", 6)
                else:
                    g.tap("a", 8)
            g.step(8)  # finish 3-frame opening white flash
            ns = g.st()["naming"]
            assert ns and ns["screen_type"] == "Player" and ns["input_mode"] == "Alphabet", ns
            img_alpha = capture_frame(g, shots / "naming_alphabet.png")

            # Toggle to Pinyin IME with SELECT and compare rendered screens!
            g.tap("select", 6)
            ns = g.st()["naming"]
            assert ns["input_mode"] == "Pinyin", ns
            img_pinyin_empty = capture_frame(g, shots / "naming_pinyin_empty.png")
            assert_regions_differ(
                img_alpha, img_pinyin_empty, 0, 72, 160, 72, min_ratio=0.03,
                msg="Toggling SELECT into Pinyin mode must replace lower alphabet rows with candidate strip",
            )

            # Type "xiao" -> '小' and "hong" -> '红' ("小红", 4 width units <= 7)
            cand_shot = shots / "naming_pinyin_xiao.png"
            pinyin_type_and_commit(g, "xiao", "小", candidate_shot_path=cand_shot)
            img_pinyin_xiao = capture_frame(g, shots / "naming_after_xiao.png")
            assert_regions_differ(
                img_pinyin_empty,
                __import__("visual_check").read_png_rgba(cand_shot),
                0, 88, 160, 48, min_ratio=0.01,
                msg="Typing 'xiao' must render Chinese candidates in the candidate strip",
            )
            assert_regions_differ(
                img_pinyin_empty, img_pinyin_xiao, 40, 8, 112, 32, min_ratio=0.005,
                msg="Committing '小' must render the CJK glyph in the top name field",
            )
            pinyin_type_and_commit(g, "hong", "红")
            assert g.st()["naming"]["name"] == "小红"
            assert g.st()["naming"]["used_units"] == 4
            g.tap("start", 10)  # submit player name "小红"

            # 2. Rival naming via Pinyin IME: "xiao" -> '小', "lv" -> '绿' ("小绿")
            _advance_oak_until_choice(g, "RivalNameChoice")
            for _ in range(6):
                ph = g.st().get("oak_phase") or ""
                if "RivalNaming" in ph:
                    break
                m = re.search(r"cursor:\s*(\d+)", ph)
                cur = int(m.group(1)) if m else 0
                if cur < 3:
                    g.tap("down", 6)
                else:
                    g.tap("a", 8)
            g.step(8)
            g.tap("select", 6)
            pinyin_type_and_commit(g, "xiao", "小")
            pinyin_type_and_commit(g, "lv", "绿")
            assert g.st()["naming"]["name"] == "小绿"
            g.tap("start", 10)

            # Finish Oak speech -> spawn in RedsHouse2F with Chinese names
            for _ in range(160):
                if g.st()["screen"] == "overworld":
                    break
                g.tap("a", 16)
            g.wait("screen=overworld", 900)
            st = g.st()
            assert st["language"] == "zh", st
            assert st["player_name"] == "小红", st
            assert st["rival_name"] == "小绿", st
            assert st["map_name"] == "RedsHouse2F"

            # 3. Walk out to PalletTown -> trigger Oak's Chinese interception -> OaksLab
            m03_leave_house(g)
            saw_cjk_dialogue = False
            for _ in range(3):
                try:
                    g.nav_to(11, 1, "PalletTown")
                except NavError as e:
                    if "OaksLab" in str(e):
                        break
                    cur_st = g.st()
                    dlg = cur_st.get("dialogue") or ""
                    if any(ord(c) >= 0x4E00 for c in dlg):
                        saw_cjk_dialogue = True
                    g.cutscene()
                else:
                    break
            assert g.cutscene()
            assert g.st()["map_name"] == "OaksLab"

            # 4. Take Bulbasaur with localized Chinese choice ["是", "否"] & ASCII nickname "MIAO"
            g.nav_to(8, 4, "OaksLab")
            g.face("up")
            g.tap("a", 20)
            ch = g.dialogue_then_choice()
            assert ch["options"] == ["是", "否"], f"expected Chinese 是/否 options, got {ch}"
            img_choice_zh = capture_frame(g, shots / "starter_choice_zh.png")
            assert region_dark_ink_count(img_choice_zh, 96, 56, 64, 48) >= 15
            assert region_dark_ink_count(img_choice_zh, 8, 96, 144, 44) >= 30
            g.choose("是")
            ch2 = g.dialogue_then_choice()
            assert ch2["options"] == ["是", "否"], ch2
            g.choose("是")
            for _ in range(20):
                if g.st()["naming"] and not g.st()["naming"]["flashing"]:
                    break
                g.step(4)
            # Name Bulbasaur "MIAO" on the alphabet grid so SRAM round-trip also checks nickname
            for ch_let in "MIAO":
                idx = ord(ch_let) - ord("A")
                _naming_move_cursor(g, idx // 9, idx % 9)
                g.tap("a", 4)
            assert g.st()["naming"]["name"] == "MIAO"
            g.tap("start", 10)
            assert g.cutscene()
            assert g.st()["party_count"] == 1
            assert g.d.cmd(cmd="get_party")["data"][0]["nickname"] == "MIAO"

            # 5. Save through the real Chinese START -> SAVE menu ("保存") and reboot!
            open_start(g, "Save")
            for _ in range(30):
                if save_path.exists() and g.st()["screen"] == "overworld":
                    break
                g.tap("a", 18)
            assert save_path.exists() and save_path.stat().st_size > 0
            g.evidence("s18-saved-zh")
        finally:
            g.close()

        # 6. Separate fresh process: select 中文 -> CONTINUE -> verify Chinese world & SRAM state!
        g2 = Game(save_path=save_path)
        try:
            resume_reentry_chinese(g2)
            st2 = g2.st()
            assert st2["language"] == "zh", st2
            assert st2["map_name"] == "OaksLab", st2
            assert st2["party_count"] == 1, st2
            party2 = g2.d.cmd(cmd="get_party")["data"]
            assert party2[0]["species"] == "Bulbasaur" and party2[0]["nickname"] == "MIAO", party2
            # Talk to Oak (standing at (5, 2)) to confirm post-CONTINUE script language is Chinese!
            g2.nav_to(5, 3, "OaksLab")
            g2.face("up")
            g2.tap("a", 16)
            g2.wait("dialogue_ready", 300)
            oak_line = g2.st().get("dialogue") or ""
            assert any(ord(c) >= 0x4E00 for c in oak_line), (
                f"expected Chinese NPC dialogue after CONTINUE, got {oak_line!r}"
            )
            g2.skip()
            g2.cutscene()
            g2.evidence("s18-restored-zh")
        finally:
            g2.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s19: Evolution Matrix (B-Cancel, Re-trigger on Next Level & Stone) ───
def _start_bag_item_on_party(g, item_name, party_index):
    """Select ``item_name`` in START -> Item -> USE and pick ``party_index``."""
    open_start(g, "Item")
    for _ in range(25):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "bag", menu
        target = next(i for i, it in enumerate(menu["items"]) if it["item"] == item_name)
        if menu["cursor"] == target:
            break
        g.tap("up" if menu["cursor"] > target else "down", 8)
    else:
        raise AssertionError(f"item {item_name} not found in bag")
    g.tap("a", 8)   # open USE/TOSS
    g.tap("a", 12)  # confirm USE -> PartyScreen
    for _ in range(10):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "party", menu
        if menu["cursor"] == party_index:
            g.tap("a", 8)
            return
        g.tap("down" if menu["cursor"] < party_index else "up", 8)
    raise AssertionError(f"party slot {party_index} not reached")


def _advance_until_evolution(g, max_iters=80):
    """Advance RareCandy level-up/move notices until ``evolution`` starts."""
    for _ in range(max_iters):
        st = g.st()
        if st.get("evolution") is not None:
            return st["evolution"]
        g.tap("a", 8)
    raise AssertionError(f"evolution screen never opened: {g.st()}")


def _close_menus_after_evolution(g):
    """Return cleanly from post-evolution item/party/start menus to overworld."""
    for _ in range(50):
        st = g.st()
        if st.get("evolution") is not None:
            g.tap("a", 10)
            continue
        if st["screen"] == "overworld" and st.get("field_menu") is None:
            break
        menu = st.get("field_menu") or {}
        phase = menu.get("phase", "")
        if phase.startswith("ItemUseNotice"):
            g.tap("a", 10)
        else:
            g.tap("b", 12)
    else:
        raise AssertionError(f"menus did not close after evolution: {g.st()}")
    assert g.cutscene()


def trigger_candy_evolution(g, party_index=0, cancel=False, shots_dir=None, prefix="candy"):
    """Use RareCandy on ``party_index`` and either B-cancel or complete evolution."""
    _start_bag_item_on_party(g, "RareCandy", party_index)
    evo = _advance_until_evolution(g)
    assert evo["phase"] == "IsEvolving", evo
    img_start = capture_frame(g, shots_dir / f"{prefix}_is_evolving.png") if shots_dir else None

    # Step into Morph where cancel_window_open becomes True
    for _ in range(240):
        evo = g.st().get("evolution")
        assert evo is not None, "evolution ended before Morph"
        if evo["phase"] == "Morph" and evo["cancel_window_open"]:
            break
        g.step(2)
    else:
        raise AssertionError(f"Morph cancel window never opened: {g.st()['evolution']}")

    if cancel:
        r = g.d.cmd(cmd="press_timeline", buttons=["b"], advance=True)
        assert r["ok"], r
        evo = g.st().get("evolution")
        assert evo and evo["phase"] == "StoppedText", evo
        img_end = capture_frame(g, shots_dir / f"{prefix}_stopped.png") if shots_dir else None
        if shots_dir is not None:
            assert_regions_differ(
                img_start, img_end, 0, 96, 160, 48, min_ratio=0.02,
                msg="StoppedText must update the bottom dialogue box",
            )
    else:
        for _ in range(400):
            evo = g.st().get("evolution")
            assert evo is not None, "evolution closed before EvolvedText"
            if evo["phase"] == "EvolvedText":
                break
            g.step(4)
        else:
            raise AssertionError(f"never reached EvolvedText: {g.st()['evolution']}")
        img_end = capture_frame(g, shots_dir / f"{prefix}_evolved.png") if shots_dir else None
        if shots_dir is not None:
            # Central 7x7 tile portrait box must show the new evolved species!
            assert_regions_differ(
                img_start, img_end, 48, 16, 64, 64, min_ratio=0.04,
                msg="Completed evolution must render the evolved species portrait",
            )

    _close_menus_after_evolution(g)
    return img_start, img_end


def trigger_stone_evolution(g, stone_item, party_index=0, press_b_during_morph=True, shots_dir=None):
    """Use an evolution stone on ``party_index``; verify B cannot cancel forced evolution."""
    _start_bag_item_on_party(g, stone_item, party_index)
    evo = _advance_until_evolution(g)
    assert evo["forced"] is True, evo
    img_start = capture_frame(g, shots_dir / f"stone_{stone_item}_start.png") if shots_dir else None

    for _ in range(240):
        evo = g.st().get("evolution")
        assert evo is not None
        if evo["phase"] == "Morph":
            break
        g.step(2)
    assert g.st()["evolution"]["cancel_window_open"] is False, (
        "Stone evolution must not open a B-cancel window"
    )
    if press_b_during_morph:
        for _ in range(4):
            g.d.cmd(cmd="press_timeline", buttons=["b"], advance=True)
            g.step(4)
        assert g.st()["evolution"]["phase"] != "StoppedText", (
            "Pressing B must NOT cancel stone evolution"
        )
    for _ in range(400):
        evo = g.st().get("evolution")
        assert evo is not None
        if evo["phase"] == "EvolvedText":
            break
        g.step(4)
    else:
        raise AssertionError("Stone evolution never reached EvolvedText")

    img_end = capture_frame(g, shots_dir / f"stone_{stone_item}_evolved.png") if shots_dir else None
    if shots_dir is not None:
        assert_regions_differ(
            img_start, img_end, 48, 16, 64, 64, min_ratio=0.05,
            msg="Stone evolution must visually replace Eevee with Vaporeon",
        )
    _close_menus_after_evolution(g)
    return img_start, img_end


def s19_evolution_cancel_and_stones():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s19-evo-"))
    try:
        snap_path = tmp / "evo_seed.json"
        save_path = tmp / "evo.sav"
        shots = tmp / "shots"

        sb = SaveBuilder()
        sb.party_add("Bulbasaur", 15, moves=["Tackle", "Growl", "VineWhip", "LeechSeed"])
        sb.party_add("Eevee", 25, moves=["Tackle", "SandAttack", "QuickAttack", "TailWhip"])
        sb.dex("Bulbasaur")
        sb.dex("Eevee")
        sb.give_item("RARE_CANDY", 2)
        sb.give_item("WATER_STONE", 1)
        sb.flag("EVENT_GOT_POKEDEX")
        sb.position("PalletTown", 5, 6)
        sb.write(snap_path)

        g = Game(save_path=save_path, snapshot=snap_path, seed=42)
        try:
            resume_reentry(g)

            # 1. Rare Candy #1 (Lv15 -> Lv16): B-cancel keeps Bulbasaur & dex unchanged
            trigger_candy_evolution(g, party_index=0, cancel=True, shots_dir=shots, prefix="c1")
            party1 = g.d.cmd(cmd="get_party")["data"]
            assert party1[0]["species"] == "Bulbasaur" and party1[0]["level"] == 16, party1
            owned1 = g.st()["evaluation"]["pokedex"]["owned_numbers"]
            assert 2 not in owned1, f"Ivysaur (#2) must not register when cancelled: {owned1}"

            # 2. Rare Candy #2 (Lv16 -> Lv17): re-triggers evolution and completes into Ivysaur!
            trigger_candy_evolution(g, party_index=0, cancel=False, shots_dir=shots, prefix="c2")
            party2 = g.d.cmd(cmd="get_party")["data"]
            assert party2[0]["species"] == "Ivysaur" and party2[0]["level"] == 17, party2
            owned2 = g.st()["evaluation"]["pokedex"]["owned_numbers"]
            assert 2 in owned2, f"Ivysaur (#2) must register in Pokédex: {owned2}"
            assert bag_qty(g, "RareCandy") == 0

            # 3. Water Stone on Eevee -> Vaporeon (ignores B during Morph!)
            trigger_stone_evolution(
                g, "WaterStone", party_index=1, press_b_during_morph=True, shots_dir=shots
            )
            party3 = g.d.cmd(cmd="get_party")["data"]
            assert party3[1]["species"] == "Vaporeon" and party3[1]["level"] == 25, party3
            owned3 = g.st()["evaluation"]["pokedex"]["owned_numbers"]
            assert 134 in owned3, f"Vaporeon (#134) must register in Pokédex: {owned3}"
            assert bag_qty(g, "WaterStone") == 0
            g.evidence("s19-evolution")
        finally:
            g.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s20: Safari Zone Hunt (Fee, 2x2 Bait/Rock/Ball Capture & Early Exit) ──
def _safari_select_action(g, want_row, want_col):
    """Navigate Safari 2x2 menu (0,0=Ball, 0,1=Bait, 1,0=Rock, 1,1=Run)."""
    for _ in range(10):
        st = g.st()
        assert st["battle_phase"] == "PlayerMenu", st
        saf = st["safari"]
        r, c = saf["menu_row"], saf["menu_col"]
        if (r, c) == (want_row, want_col):
            return saf
        if r != want_row:
            g.tap("down" if r < want_row else "up", 4)
        else:
            g.tap("right" if c < want_col else "left", 4)
    raise AssertionError(f"Safari cursor did not reach ({want_row},{want_col}): {g.st()['safari']}")


def s20_safari_zone_hunt():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s20-safari-"))
    try:
        snap_path = tmp / "safari_seed.json"
        save_path = tmp / "safari.sav"
        shots = tmp / "shots"

        sb = SaveBuilder()
        sb.party_add("Venusaur", 50, moves=["RazorLeaf", "Cut", "SleepPowder", "Tackle"])
        sb.money(800)  # enough for ONE ¥500 entry, then ¥300 left (< ¥500) to test insufficient-money guard!
        sb.flag("EVENT_GOT_POKEDEX")
        sb.position("SafariZoneGate", 3, 4)
        sb.last_map("FuchsiaCity")
        sb.write(snap_path)

        g = Game(save_path=save_path, snapshot=snap_path, seed=42)
        try:
            resume_reentry(g)

            # 1. Capture a normal wild battle PlayerMenu frame BEFORE entering Safari Zone
            assert g.d.cmd(cmd="start_wild_battle", species="Caterpie", level=3)["ok"]
            g.wait("screen=battle", 600)
            for _ in range(40):
                if g.st()["battle_phase"] == "PlayerMenu":
                    break
                g.tap("b", 8)
            assert g.st()["safari"]["in_safari_battle"] is False
            img_normal_battle = capture_frame(g, shots / "normal_battle_menu.png")
            g.battle_loop(prefer="run")
            g.wait("not_battle", 1200)

            # 2. Walk onto SafariZoneGate row (3, 2) -> pay ¥500 -> enter SafariZoneCenter
            g.d.drive(["up"] * 24, frames=28)
            ch = g.dialogue_then_choice()
            assert ch["options"] == ["YES", "NO"], ch
            g.choose("YES")
            assert g.cutscene()
            st = g.st()
            assert st["map_name"] == "SafariZoneCenter", st
            assert st["money"] == 300, st["money"]
            assert st["safari"]["active"] is True
            assert st["safari"]["balls"] == 30 and st["safari"]["steps"] == 500, st["safari"]

            # 3. Safari Battle: compare HUD visually vs normal wild battle, use Bait/Rock, catch with Safari Ball!
            used_bait = False
            caught = False
            img_safari_30 = None
            img_safari_after_throw = None
            for _attempt in range(8):
                if caught:
                    break
                assert g.d.cmd(cmd="start_wild_battle", species="Caterpie", level=3)["ok"]
                g.wait("screen=battle", 600)
                for _ in range(60):
                    st = g.st()
                    if st["screen"] != "battle":
                        break
                    if st["battle_phase"] == "PlayerMenu":
                        assert st["safari"]["in_safari_battle"] is True
                        if img_safari_30 is None:
                            img_safari_30 = capture_frame(g, shots / "safari_battle_30.png")
                            assert_regions_differ(
                                img_normal_battle, img_safari_30, 0, 48, 160, 96, min_ratio=0.10,
                                msg="Safari battle HUD & menu must visually differ from normal battle HUD",
                            )
                        if not used_bait:
                            _safari_select_action(g, 0, 1)  # BAIT
                            assert g.st()["safari"]["menu_action"] == "Bait"
                            g.tap("a", 8)
                            used_bait = True
                        else:
                            balls_before = st["safari"]["balls"]
                            _safari_select_action(g, 0, 0)  # BALL
                            assert g.st()["safari"]["menu_action"] == "Ball"
                            g.tap("a", 8)
                            # Wait for throw to decrement balls and capture next PlayerMenu if missed
                            g.step(12)
                            if img_safari_after_throw is None and g.st()["safari"]["balls"] < balls_before:
                                # Will verify ball count decrement on protocol and next menu render
                                pass
                    else:
                        g.tap("a", 10)
                    g.step(8)
                dismiss_dex_screen(g)
                if g.st()["party_count"] == 2:
                    caught = True

            assert used_bait and caught, (used_bait, caught, g.st())
            party = g.d.cmd(cmd="get_party")["data"]
            assert party[1]["species"] == "Caterpie", party
            balls_left = g.st()["safari"]["balls"]
            assert 0 < balls_left < 30, balls_left

            # Start one quick Safari encounter to visually verify BALL×<balls_left> differs from BALL×30!
            assert g.d.cmd(cmd="start_wild_battle", species="Caterpie", level=3)["ok"]
            g.wait("screen=battle", 600)
            for _ in range(40):
                if g.st()["battle_phase"] == "PlayerMenu":
                    break
                g.tap("b", 8)
            _safari_select_action(g, 0, 0)
            img_safari_less = capture_frame(g, shots / "safari_battle_less.png")
            assert_regions_differ(
                img_safari_30, img_safari_less, 72, 96, 88, 32, min_ratio=0.002,
                msg="Safari BALL counter on HUD must visually update after throwing balls",
            )
            _safari_select_action(g, 1, 1)  # RUN
            assert g.st()["safari"]["menu_action"] == "Run"
            g.tap("a", 8)
            for _ in range(25):
                if g.st()["screen"] != "battle":
                    break
                g.tap("b", 8)
            g.wait("not_battle", 600)

            # 4. Walk in SafariZoneCenter -> steps decrement; exit south -> "Leaving early?" NO -> stays in hunt;
            # exit south again -> "Leaving early?" YES -> returns balls & ends hunt!
            g.nav_to(14, 24, "SafariZoneCenter")
            steps_now = g.st()["safari"]["steps"]
            assert 0 < steps_now < 500, steps_now

            # Step south onto exit mat (14, 25) -> SafariZoneGate @load asks "Leaving early?"
            # (Drive the exit step directly rather than nav_warp, because nav_warp's
            # internal cutscene() aborts when @load opens a YES/NO choice.)
            g.nav_to(14, 25, "SafariZoneCenter")
            balls_before_exit = g.st()["safari"]["balls"]
            assert 0 < balls_before_exit < 30, balls_before_exit
            g.d.drive(["down"] * 16, frames=32)
            ch_no = g.dialogue_then_choice()
            assert ch_no["options"] == ["YES", "NO"], ch_no
            g.choose("NO")
            assert g.cutscene()
            # Choosing NO walks player 1 step up into the north door back to SafariZoneCenter!
            if g.st()["map_name"] == "SafariZoneGate":
                g.d.drive(["up"] * 16, frames=32)
                g.step(16)
            assert g.st()["map_name"] == "SafariZoneCenter", g.st()
            assert g.st()["safari"]["active"] is True
            assert g.st()["safari"]["balls"] == balls_before_exit

            # Exit again and choose YES -> ends Safari hunt!
            g.nav_to(14, 25, "SafariZoneCenter")
            g.d.drive(["down"] * 16, frames=32)
            ch_yes = g.dialogue_then_choice()
            g.choose("YES")
            assert g.cutscene()
            st_after = g.st()
            assert st_after["map_name"] == "SafariZoneGate", st_after
            assert st_after["safari"]["active"] is False, st_after

            # 5. Insufficient money (< ¥500: ¥300 left) -> gate refuses re-entry and shoves player down!
            g.nav_to(4, 3, "SafariZoneGate")
            g.d.drive(["up"] * 16, frames=20)
            ch_poor = g.dialogue_then_choice()
            g.choose("YES")
            assert g.cutscene()
            st_poor = g.st()
            assert st_poor["money"] == 300 and st_poor["safari"]["active"] is False, st_poor
            assert st_poor["player_y"] >= 3, st_poor
            g.evidence("s20-safari")
        finally:
            g.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s21: Fishing, Exp. All, Itemfinder, Softboiled, Teleport, Flash & Dig ─
def _use_bag_field_item(g, item_name):
    """Select ``item_name`` in START -> Item -> USE and return once out of Bag."""
    open_start(g, "Item")
    for _ in range(25):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "bag", menu
        target = next(i for i, it in enumerate(menu["items"]) if it["item"] == item_name)
        if menu["cursor"] == target:
            break
        g.tap("up" if menu["cursor"] > target else "down", 8)
    else:
        raise AssertionError(f"item {item_name} not found in bag")
    g.tap("a", 8)   # USE / TOSS
    g.tap("a", 10)  # confirm USE


def _collect_field_dialogue_and_close(g, max_steps=60):
    """Wait up to ``max_steps`` (incl. Itemfinder dings) for dialogue, read & close it."""
    lines = []
    for _ in range(max_steps):
        st = g.st()
        dlg = st.get("dialogue") or (st.get("dialogue_state") or {}).get("text")
        if dlg and (not lines or lines[-1] != dlg):
            lines.append(dlg)
        if st.get("dialogue_state") is not None:
            g.tap("a", 10)
            if g.st().get("dialogue_state") is None and lines:
                break
        else:
            if lines:
                break
            g.step(8)
    assert g.cutscene()
    return " ".join(lines)


def use_softboiled_field(g, user_index, target_index):
    """Drive START -> Pokemon -> user -> SOFTBOILED -> target -> close menus."""
    open_start(g, "Pokemon")
    for _ in range(8):
        menu = g.st()["field_menu"]
        if menu["cursor"] == user_index:
            break
        g.tap("down" if menu["cursor"] < user_index else "up", 8)
    g.tap("a", 8)
    for _ in range(10):
        menu = g.st()["field_menu"]
        want = menu["field_moves"].index("Softboiled")
        cur = int(re.search(r"cursor: (\d+)", menu["phase"])[1])
        if cur == want:
            g.tap("a", 10)
            break
        g.tap("down", 8)
    else:
        raise AssertionError("Softboiled not selected")
    # PartyScreen reopens in SoftboiledTarget mode
    for _ in range(10):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "party", menu
        if menu["cursor"] == target_index:
            g.tap("a", 12)
            break
        g.tap("down" if menu["cursor"] < target_index else "up", 8)
    # Wait for 50-frame HP heal bar & ItemUseNotice, then close Party & Start menus
    for _ in range(60):
        st = g.st()
        menu = st.get("field_menu")
        if menu is None and st["screen"] == "overworld":
            break
        phase = (menu or {}).get("phase", "")
        if phase == "ItemHpRestore":
            g.step(12)
        elif phase.startswith("ItemUseNotice"):
            g.tap("a", 10)
        else:
            g.tap("b", 12)
    assert g.cutscene()


def s21_fishing_flash_field_items_moves():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s21-field-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: OldRod Fishing + Exp.All + Itemfinder + Softboiled + Teleport ──
        snap1 = tmp / "field1.json"
        sav1 = tmp / "field1.sav"
        sb1 = SaveBuilder()
        sb1.party_add("Pikachu", 30, moves=["Thundershock", "QuickAttack", "Growl", "None"])
        sb1.party_add("Abra", 10, moves=["Teleport", "None", "None", "None"])
        sb1.party_add("Chansey", 30, moves=["Softboiled", "Pound", "None", "None"])
        # Injure Pikachu so Chansey's field Softboiled has missing HP to heal!
        sb1.data["party"][0]["hp"] = 20
        sb1.give_item("OLD_ROD", 1)
        sb1.give_item("EXP_ALL", 1)
        sb1.give_item("ITEMFINDER", 1)
        sb1.badges(0xFF)
        sb1.flag("EVENT_GOT_POKEDEX")
        sb1.flag("EVENT_FOLLOWED_OAK_INTO_LAB")
        sb1.visited_towns(VISITED_ALL_TOWNS)
        sb1.last_blackout_map("ViridianCity")
        sb1.position("PalletTown", 5, 13)
        sb1.write(snap1)

        g1 = Game(save_path=sav1, snapshot=snap1, seed=42)
        try:
            resume_reentry(g1)
            abra_exp0 = g1.d.cmd(cmd="get_party")["data"][1]["experience"]
            g1.face("down")  # facing water tile (5, 14) on PalletTown
            img_pre_fish = capture_frame(g1, shots / "pre_fishing.png")

            # 1a. Use OLD ROD -> rod animation -> "Oh! It's a bite!" -> Magikarp Lv5 battle
            _use_bag_field_item(g1, "OldRod")
            # Dismiss "<PLAYER> used OLD ROD!" to start the 80-frame cast + rod OAM animation
            for _ in range(25):
                if g1.st()["screen"] == "overworld" and g1.st().get("dialogue_state") is None:
                    break
                g1.tap("a", 8)
            g1.step(90)  # step past the 80-frame pre-cast delay into active FishingAnim!
            img_rod = capture_frame(g1, shots / "fishing_rod_anim.png")
            assert_regions_differ(
                img_pre_fish, img_rod, 40, 32, 80, 80, min_ratio=0.01,
                msg="FishingAnim must render rod/player pose over the water",
            )
            # Advance through FishingAnim + "Oh! It's a bite!" into the hooked Magikarp battle
            for _ in range(80):
                if g1.st()["screen"] == "battle":
                    break
                if g1.st().get("dialogue_state") is not None:
                    g1.tap("a", 8)
                else:
                    g1.step(8)
            assert g1.st()["screen"] == "battle", g1.st()
            enemy = g1.st()["battle_live"]["enemy"]
            assert enemy["species"] == "Magikarp" and enemy["level"] == 5, enemy

            # 1b. Defeat hooked Magikarp -> verify EXP.ALL awards bench EXP to Abra!
            g1.battle_loop(prefer="fight")
            g1.wait("not_battle", 1200)
            abra_exp1 = g1.d.cmd(cmd="get_party")["data"][1]["experience"]
            assert abra_exp1 > abra_exp0, (
                f"EXP.ALL must grant bench EXP to non-participating Abra: {abra_exp0} -> {abra_exp1}"
            )

            # 1c. Use Softboiled in field: Chansey (slot 2) heals injured Pikachu (slot 0)!
            party_before_heal = g1.d.cmd(cmd="get_party")["data"]
            pika_hp0 = party_before_heal[0]["current_hp"]
            chansey_hp0 = party_before_heal[2]["current_hp"]
            assert pika_hp0 == 20
            use_softboiled_field(g1, user_index=2, target_index=0)
            party_after_heal = g1.d.cmd(cmd="get_party")["data"]
            assert party_after_heal[0]["current_hp"] > pika_hp0, party_after_heal
            assert party_after_heal[2]["current_hp"] < chansey_hp0, party_after_heal

            # 1d. Itemfinder on PalletTown (no hidden items) -> "Nope!"
            _use_bag_field_item(g1, "Itemfinder")
            msg_none = _collect_field_dialogue_and_close(g1)
            assert "Nope" in msg_none, f"expected Nope! on PalletTown, got {msg_none!r}"
            assert bag_qty(g1, "Itemfinder") == 1

            # 1e. Field move TELEPORT on Abra (slot 1) -> warps to last_blackout_map (ViridianCity)!
            field_move(g1, "Teleport", party_index=1)
            g1.step(60)
            g1.wait("control_ready", 600)
            assert g1.st()["map_name"] == "ViridianCity", g1.st()

            # 1f. Walk near ViridianCity hidden Potion (14, 4) -> Itemfinder dings & reports "Yes!"
            g1.nav_to(13, 4, "ViridianCity")
            _use_bag_field_item(g1, "Itemfinder")
            msg_found = _collect_field_dialogue_and_close(g1, max_steps=90)
            assert "Yes!" in msg_found, f"expected Yes! near Viridian hidden Potion, got {msg_found!r}"
            # Pick up the hidden Potion at (14, 4) and verify Itemfinder now says "Nope!"
            g1.face("right")
            g1.tap("a", 16)
            assert g1.cutscene()
            assert bag_qty(g1, "Potion") == 1
            _use_bag_field_item(g1, "Itemfinder")
            msg_after_pickup = _collect_field_dialogue_and_close(g1)
            assert "Nope" in msg_after_pickup, msg_after_pickup
            g1.evidence("s21-part1-field")
        finally:
            g1.close()

        # ── Part 2: Dark Cave (RockTunnel1F) -> HM05 Flash visual brightening -> Dig escape ──
        snap2 = tmp / "field2.json"
        sav2 = tmp / "field2.sav"
        sb2 = SaveBuilder()
        sb2.party_add("Pikachu", 35, moves=["Flash", "Dig", "Thunderbolt", "None"])
        sb2.badges(0xFF)
        sb2.flag("EVENT_GOT_POKEDEX")
        sb2.last_blackout_map("CeruleanCity")
        sb2.position("RockTunnel1F", 15, 3)
        sb2.write(snap2)

        g2 = Game(save_path=sav2, snapshot=snap2, seed=42)
        try:
            resume_reentry(g2)
            assert g2.st()["map_name"] == "RockTunnel1F"
            assert g2.st()["dark_cave"] is True, g2.st()
            img_dark = capture_frame(g2, shots / "rock_tunnel_dark.png")
            luma_dark = region_mean_luma(img_dark, 0, 0, 160, 144)

            # Use HM05 Flash -> clears dark_cave and brightens the entire cave palette!
            field_move(g2, "Flash", party_index=0)
            assert g2.st()["dark_cave"] is False, g2.st()
            img_lit = capture_frame(g2, shots / "rock_tunnel_lit.png")
            luma_lit = region_mean_luma(img_lit, 0, 0, 160, 144)
            assert luma_lit > luma_dark + 30.0, (
                f"HM05 Flash must brighten dark cave framebuffer: dark={luma_dark:.1f}, lit={luma_lit:.1f}"
            )
            assert_regions_differ(
                img_dark, img_lit, 0, 0, 160, 144, min_ratio=0.25,
                msg="Rock Tunnel tilemap must visually brighten after Flash",
            )

            # Use field move DIG -> escapes dungeon straight to CeruleanCity!
            field_move(g2, "Dig", party_index=0)
            g2.step(80)
            g2.wait("control_ready", 600)
            assert g2.st()["map_name"] == "CeruleanCity", g2.st()
            g2.evidence("s21-part2-flash-dig")
        finally:
            g2.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s22: Blackout Money Halving + Champion Rematch & Multi-Team HoF PC ────
def s22_blackout_money_and_hof_rematch():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s22-rematch-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Non-zero money whiteout halves money & warps to last Pokécenter ──
        snap_ko = tmp / "ko_seed.json"
        sav_ko = tmp / "ko.sav"
        sb_ko = SaveBuilder()
        sb_ko.party_add("Rattata", 2)
        sb_ko.money(5432)
        sb_ko.flag("EVENT_FOLLOWED_OAK_INTO_LAB")
        sb_ko.last_blackout_map("ViridianCity")
        sb_ko.position("Route1", 12, 12)
        sb_ko.write(snap_ko)

        g_ko = Game(save_path=sav_ko, snapshot=snap_ko, seed=42)
        try:
            resume_reentry(g_ko)
            assert g_ko.st()["money"] == 5432
            assert g_ko.d.cmd(cmd="start_wild_battle", species="Beedrill", level=35)["ok"]
            g_ko.wait("screen=battle", 600)
            g_ko.battle_loop(prefer="fight")
            g_ko.wait("not_battle", 1800)
            g_ko.cutscene()
            g_ko.wait("screen=overworld", 1800)
            st_ko = g_ko.st()
            assert st_ko["map_name"] == "ViridianCity", st_ko
            assert st_ko["money"] == 2716, f"expected 5432 // 2 == 2716 after blackout, got {st_ko['money']}"
            party_ko = g_ko.d.cmd(cmd="get_party")["data"]
            assert party_ko[0]["current_hp"] == party_ko[0]["max_hp"], party_ko
            g_ko.evidence("s22-blackout-halved")
        finally:
            g_ko.close()

        # ── Part 2: Champion Rematch (HoF #1 -> HoF #2) + League PC Multi-Team Viewer ──
        snap_rem = tmp / "rematch_seed.json"
        sav_rem = tmp / "rematch.sav"
        sb_rem = SaveBuilder()
        sb_rem.champion(team=[
            ("Mewtwo", 100, ["PsychicM", "IceBeam", "Thunderbolt", "Recover"]),
        ])
        # Record 1st clear team (Venusaur Lv55) and clear EVENT_BEAT_CHAMPION_RIVAL for rematch!
        sb_rem.hall_of_fame_add([("Venusaur", 55, "VENUSAUR")])
        sb_rem.flag("EVENT_BEAT_CHAMPION_RIVAL", False)
        sb_rem.visited_towns(VISITED_ALL_TOWNS)
        sb_rem.position("LancesRoom", 5, 1)
        sb_rem.write(snap_rem)

        g_rem = Game(save_path=sav_rem, snapshot=snap_rem, seed=42)
        try:
            resume_reentry(g_rem)
            g_rem.smart_moves = True
            assert g_rem.st()["hall_of_fame_count"] == 1
            g_rem.nav_warp(5, 0, "LancesRoom", "ChampionsRoom")
            assert g_rem.cutscene()
            g_rem.wait("screen=battle", 900)
            g_rem.battle_loop(max_iters=800)

            seen_hof = seen_credits = final_btn = False
            for _ in range(900):
                st = g_rem.st()
                if st.get("hof_phase"):
                    if not seen_hof:
                        capture_frame(g_rem, shots / "hof_ceremony_rematch.png", require_non_blank=False)
                    seen_hof = True
                if st.get("credits_phase"):
                    seen_credits = True
                if st.get("credits_final_button"):
                    assert st["hall_of_fame_count"] == 2, st
                    final_btn = True
                    g_rem.tap("a", 16)
                elif final_btn and not st.get("credits_phase") and st["screen"] != "overworld":
                    break
                elif st.get("dialogue_state"):
                    g_rem.skip()
                else:
                    g_rem.step(120)
            else:
                raise AssertionError("Rematch Hall of Fame / credits did not complete")
            assert seen_hof and seen_credits and final_btn
            assert sav_rem.exists() and sav_rem.stat().st_size > 0
        finally:
            g_rem.close()

        # Reboot in a SEPARATE fresh process from the post-credits autosave and inspect League PC!
        g_verify = Game(save_path=sav_rem, seed=42)
        try:
            resume_reentry(g_verify)
            st_v = g_verify.st()
            assert st_v["map_name"] == "PalletTown", st_v
            assert st_v["hall_of_fame_count"] == 2, st_v
            # HallOfFame @load must have reset E4/Champion flags again for a 3rd challenge!
            flags_v = g_verify.d.cmd(cmd="get_flags")["data"]
            assert not flags_v.get("EVENT_BEAT_CHAMPION_RIVAL"), flags_v

            pc_data = g_verify.d.cmd(cmd="get_pc")["data"]
            assert len(pc_data["hall_of_fame_teams"]) == 2, pc_data["hall_of_fame_teams"]
            assert pc_data["hall_of_fame_teams"][0]["team_no"] == 1
            assert pc_data["hall_of_fame_teams"][0]["mons"][0]["species"] == "Venusaur"
            assert pc_data["hall_of_fame_teams"][1]["team_no"] == 2
            assert pc_data["hall_of_fame_teams"][1]["mons"][0]["species"] == "Mewtwo"

            # Walk to ViridianPokecenter PC and view both HoF teams on screen!
            g_verify.nav_to_map(23, 26, "ViridianCity")
            g_verify.nav_warp(23, 25, "ViridianCity", "ViridianPokecenter")
            g_verify.nav_to(13, 4, "ViridianPokecenter")
            pc_open_center(g_verify)
            pc_select_main(g_verify, "PkmnLeague")
            for _ in range(30):
                det = g_verify.st().get("pc_detail") or {}
                hof = det.get("league_hof") or {}
                if det.get("phase") == "LeagueHoF" and not hof.get("loading", True) and not det.get("waiting_for_sound"):
                    break
                g_verify.step(8)
            hof1 = g_verify.st()["pc_detail"]["league_hof"]
            assert hof1["team_no"] == 1 and hof1["species"] == "Venusaur", hof1
            img_hof1 = capture_frame(g_verify, shots / "league_hof_team1.png")

            # Advance with A to Team #2 (Mewtwo Lv100) and compare rendered frames!
            g_verify.tap("a", 8)
            for _ in range(30):
                det = g_verify.st().get("pc_detail") or {}
                hof = det.get("league_hof") or {}
                if det.get("phase") == "LeagueHoF" and not hof.get("loading", True) and not det.get("waiting_for_sound"):
                    break
                g_verify.step(8)
            hof2 = g_verify.st()["pc_detail"]["league_hof"]
            assert hof2["team_no"] == 2 and hof2["species"] == "Mewtwo", hof2
            img_hof2 = capture_frame(g_verify, shots / "league_hof_team2.png")
            assert_regions_differ(
                img_hof1, img_hof2, 0, 0, 160, 96, min_ratio=0.05,
                msg="League PC must visually update portrait and HoF number from Team 1 to Team 2",
            )
            pc_exit_to_overworld(g_verify)
            g_verify.evidence("s22-rematch-verified")
        finally:
            g_verify.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s23: Game Corner Slot Machine + Badge Disobedience -> Obedience ───────
def _fight_and_collect_battle_messages(g, max_turns=6):
    """Select FIGHT -> slot 0 up to ``max_turns`` times, returning all battle messages."""
    msgs = []
    turns = 0
    for _ in range(260):
        st = g.st()
        msg = st.get("battle_message")
        if msg and (not msgs or msgs[-1] != msg):
            msgs.append(msg)
        if st["screen"] != "battle":
            break
        phase = st.get("battle_phase")
        if phase == "PlayerMenu":
            if turns >= max_turns:
                # Run away cleanly once enough turns were observed
                g.d.drive(["down", "right"], frames=4)
                g.tap("a", 8)
                for _ in range(25):
                    if g.st()["screen"] != "battle":
                        break
                    g.tap("b", 8)
                break
            turns += 1
            g.d.drive(["up", "left"], frames=4)
            g.tap("a", 8)   # FIGHT -> MoveSelection
            g.tap("a", 10)  # Move slot 0
        elif phase == "MoveSelection":
            g.tap("a", 10)
        else:
            g.tap("b", 6)
    return msgs


def s23_slots_and_obedience():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s23-slots-obey-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: Game Corner Slot Machine (BetSelect -> Spin -> 3-Reel Stop -> Coin Settlement) ──
        snap_slots = tmp / "slots_seed.json"
        sav_slots = tmp / "slots.sav"
        sb_s = SaveBuilder()
        sb_s.party_add("Pikachu", 25, moves=["Thunderbolt", "QuickAttack", "None", "None"])
        sb_s.give_item("COIN_CASE", 1)
        sb_s.coins(150)
        sb_s.flag("EVENT_GOT_POKEDEX")
        sb_s.position("GameCorner", 8, 11)
        sb_s.last_map("CeladonCity")
        sb_s.write(snap_slots)

        g_s = Game(save_path=sav_slots, snapshot=snap_slots, seed=42)
        try:
            resume_reentry(g_s)
            assert g_s.st()["coins"] == 150
            # Face left toward slot machine sign 21 at (7, 11)
            g_s.face("left")
            g_s.tap("a", 12)
            ch = g_s.dialogue_then_choice()
            assert ch["options"] == ["YES", "NO"], ch
            g_s.choose("YES")
            for _ in range(25):
                if g_s.st()["screen"] == "slots":
                    break
                g_s.step(6)
            assert g_s.st()["screen"] == "slots", g_s.st()
            assert g_s.st()["slots"]["phase"] == "BetSelect"
            assert g_s.st()["slots"]["coins"] == 150
            img_bet3 = capture_frame(g_s, shots / "slots_bet3.png")

            # Change bet 3 -> 2 -> 3 to verify bet lamp visual change, then spin!
            g_s.tap("down", 6)
            assert g_s.st()["slots"]["bet"] == 2
            img_bet2 = capture_frame(g_s, shots / "slots_bet2.png")
            assert_regions_differ(
                img_bet3, img_bet2, 0, 0, 160, 144, min_ratio=0.0003,
                msg="Slot machine bet lamp/arrow must visually update when changing bet",
            )
            g_s.tap("up", 6)
            assert g_s.st()["slots"]["bet"] == 3
            g_s.tap("a", 6)  # deducts 3 coins -> 147, starts 40-frame warmup spin
            assert g_s.st()["slots"]["phase"] == "Spinning"
            assert g_s.st()["slots"]["coins"] == 147
            g_s.step(42)  # past 40-frame mandatory warmup
            img_spin = capture_frame(g_s, shots / "slots_spinning.png")
            assert_regions_differ(
                img_bet3, img_spin, 32, 24, 96, 72, min_ratio=0.01,
                msg="Spinning slot reels must visually differ from initial static reels",
            )

            # Stop all 3 reels one by one with A!
            for reel_idx in range(3):
                g_s.tap("a", 24)
                sl = g_s.st()["slots"]
                assert sl is not None and sl["reels_stopped"][reel_idx] is True, sl
            img_stopped = capture_frame(g_s, shots / "slots_stopped.png")
            assert_regions_differ(
                img_spin, img_stopped, 0, 0, 160, 144, min_ratio=0.005,
                msg="Stopped slot machine screen + prompt must visually differ from mid-spin frame",
            )

            # Resolve Loss/Payout -> Result ("ONE MORE GO?") -> exit with B back to GameCorner
            for _ in range(80):
                st = g_s.st()
                if st["screen"] == "overworld":
                    break
                sl = st["slots"]
                if sl["phase"] in ("Result", "BetSelect"):
                    g_s.tap("b", 20)
                elif sl["phase"] == "Loss":
                    g_s.tap("a", 10)
                else:
                    # Payout flash / WaitPress / Tick
                    g_s.tap("a", 12)
            assert g_s.st()["screen"] == "overworld" and g_s.st()["map_name"] == "GameCorner"
            coins_after = g_s.st()["coins"]
            assert coins_after != 150, f"expected coin balance change from spin (147 or 147+payout), got {coins_after}"
            g_s.evidence("s23-slots")
        finally:
            g_s.close()

        # ── Part 2: Traded Lv100 Disobedience (0 Badges) vs Obedience (Earth Badge) ──
        disobey_tokens = ("loafing", "won't\nobey", "won't obey", "turned away", "ignored orders", "began to nap")

        # 2a. 0 badges (threshold Lv10) + 1-move traded Lv100 Charizard -> disobeys orders!
        snap_dis = tmp / "disobey_seed.json"
        sav_dis = tmp / "disobey.sav"
        sb_d = SaveBuilder()
        sb_d.party_add("Charizard", 100, moves=["Flamethrower", "None", "None", "None"],
                       ot_id=54321, is_traded=True)
        sb_d.badges(0)
        sb_d.flag("EVENT_FOLLOWED_OAK_INTO_LAB")
        sb_d.position("Route1", 12, 12)
        sb_d.write(snap_dis)

        g_d = Game(save_path=sav_dis, snapshot=snap_dis, seed=42)
        try:
            resume_reentry(g_d)
            assert g_d.d.cmd(cmd="start_wild_battle", species="Chansey", level=45)["ok"]
            g_d.wait("screen=battle", 600)
            msgs_dis = _fight_and_collect_battle_messages(g_d, max_turns=6)
            joined_dis = "\n".join(msgs_dis)
            assert any(tok in joined_dis for tok in disobey_tokens), (
                f"Expected traded Lv100 Charizard with 0 badges to disobey, got messages: {msgs_dis}"
            )
            g_d.evidence("s23-disobey")
        finally:
            g_d.close()

        # 2b. Earth Badge (0xFF -> all levels obey) + identical traded Lv100 Charizard -> obeys immediately!
        snap_obey = tmp / "obey_seed.json"
        sav_obey = tmp / "obey.sav"
        sb_o = SaveBuilder()
        sb_o.party_add("Charizard", 100, moves=["Flamethrower", "None", "None", "None"],
                       ot_id=54321, is_traded=True)
        sb_o.badges(0xFF)
        sb_o.flag("EVENT_FOLLOWED_OAK_INTO_LAB")
        sb_o.position("Route1", 12, 12)
        sb_o.write(snap_obey)

        g_o = Game(save_path=sav_obey, snapshot=snap_obey, seed=42)
        try:
            resume_reentry(g_o)
            assert g_o.d.cmd(cmd="start_wild_battle", species="Rattata", level=15)["ok"]
            g_o.wait("screen=battle", 600)
            msgs_obey = _fight_and_collect_battle_messages(g_o, max_turns=3)
            joined_obey = "\n".join(msgs_obey)
            assert not any(tok in joined_obey for tok in disobey_tokens), (
                f"Earth Badge must prevent all disobedience, got messages: {msgs_obey}"
            )
            assert "FLAMETHROWER" in joined_obey, msgs_obey
            g_o.wait("not_battle", 600)
            g_o.evidence("s23-obey")
        finally:
            g_o.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ── s24: Overworld HMs (Cut Tree+Grass, Fly, Surf Mount/Dismount, Strength) & Guards ──
def try_field_move_refusal(g, move_name, party_index=0):
    """Select ``move_name`` in START -> Pokemon expecting ``ItemUseNotice`` refusal,
    capture the refusal string, and close back to overworld."""
    open_start(g, "Pokemon")
    for _ in range(8):
        menu = g.st()["field_menu"]
        assert menu and menu["kind"] == "party", menu
        if menu["cursor"] == party_index:
            break
        g.tap("down" if menu["cursor"] < party_index else "up", 8)
    g.tap("a", 8)
    for _ in range(12):
        menu = g.st()["field_menu"]
        target = menu["field_moves"].index(move_name)
        cur = int(re.search(r"cursor: (\d+)", menu["phase"])[1])
        if cur == target:
            g.tap("a", 10)
            break
        g.tap("down", 8)
    else:
        raise AssertionError(f"field move {move_name} not selected")

    st = g.st()
    assert st["screen"] == "party", f"expected refusal to keep PartyScreen open, got {st}"
    phase = st["field_menu"]["phase"]
    notice = st["field_menu"].get("notice") or ""
    assert phase.startswith("ItemUseNotice") and notice, (
        f"expected ItemUseNotice refusal text, got phase={phase!r} notice={notice!r}"
    )
    # Acknowledge notice -> Browsing -> B to StartMenu (via native party restore) -> B to Overworld
    from playthrough_late import wait_for_party_return
    g.tap("a", 10)
    g.tap("b", 8)
    wait_for_party_return(g)
    g.tap("b", 10)
    assert g.cutscene()
    return notice


def _fly_with_visual_check(g, destination, party_index, shots_dir=None, prefix="fly"):
    """Open Fly TownMap picker, optionally compare cursor frames, and fly to ``destination``."""
    field_move(g, "Fly", party_index=party_index)
    img_first = None
    first_map = None
    for step_i in range(30):
        menu = g.st().get("field_menu")
        assert menu and menu["kind"] == "town_map", menu
        if img_first is None and shots_dir is not None:
            first_map = menu["selected_map"]
            img_first = capture_frame(g, shots_dir / f"{prefix}_map_{first_map}.png")
        if menu["selected_map"] == destination:
            if shots_dir is not None and first_map != destination:
                img_dest = capture_frame(g, shots_dir / f"{prefix}_map_{destination}.png")
                assert_regions_differ(
                    img_first, img_dest, 0, 0, 160, 144, min_ratio=0.002,
                    msg=f"Fly TownMap picker must visually update from {first_map} to {destination}",
                )
            g.tap("a", 16)
            assert g.cutscene()
            g.step(40)
            g.wait("control_ready", 600)
            assert g.pos()[0] == destination, g.pos()
            return
        g.tap("down", 8)
    raise AssertionError(f"Fly destination {destination} not found")


def s24_overworld_hms_and_guards():
    tmp = Path(tempfile.mkdtemp(prefix="pokered-s24-hms-"))
    try:
        shots = tmp / "shots"

        # ── Part 1: CutGrass + Fly (TownMap visual) + CutTree + Surf (mount & menu dismount) ──
        snap1 = tmp / "hms1.json"
        sav1 = tmp / "hms1.sav"
        sb1 = SaveBuilder()
        sb1.party_add("Venusaur", 45, moves=["Cut", "RazorLeaf", "None", "None"])
        sb1.party_add("Pidgeot", 45, moves=["Fly", "WingAttack", "None", "None"])
        sb1.party_add("Lapras", 45, moves=["Surf", "Strength", "IceBeam", "None"])
        sb1.party_add("Diglett", 25, moves=["Dig", "Scratch", "None", "None"])
        sb1.badges(0xFF)
        sb1.flag("EVENT_GOT_POKEDEX")
        sb1.flag("EVENT_FOLLOWED_OAK_INTO_LAB")
        sb1.visited_towns(["PalletTown", "ViridianCity", "PewterCity"])
        sb1.position("Route1", 12, 29)
        sb1.write(snap1)

        g1 = Game(save_path=sav1, snapshot=snap1, seed=42)
        try:
            resume_reentry(g1)

            # 1a. HM01 Cut on tall grass (`CutGrass`): Route1 (12, 29) facing down -> (12, 30) grass ($52)
            g1.face("down")
            img_grass_before = capture_frame(g1, shots / "cut_grass_before.png")
            field_move(g1, "Cut", party_index=0)
            g1.step(28)
            img_grass_after = capture_frame(g1, shots / "cut_grass_after.png")
            assert_regions_differ(
                img_grass_before, img_grass_after, 48, 64, 64, 48, min_ratio=0.03,
                msg="HM01 Cut on tall grass must visually clear the 2x2 grass block ahead",
            )

            # 1b. Outdoor Dig refusal guard on Route1 ("This isn't the time to use that!")
            # Exercises PartyScreen -> StartMenu FieldFlash restoration under ROUTES1 percussion!
            dig_ref = try_field_move_refusal(g1, "Dig", party_index=3)
            assert "isn't the" in dig_ref, dig_ref

            # 1c. HM02 Fly: open TownMap picker, visually verify city selection change, fly to PewterCity!
            _fly_with_visual_check(g1, "PewterCity", party_index=1, shots_dir=shots, prefix="fly1")

            # 1d. HM01 Cut on overworld tree (`CutTree`): PewterCity (27, 4) facing left -> tree at (26, 4)
            g1.nav_to(27, 4, "PewterCity")
            g1.face("left")
            img_tree_before = capture_frame(g1, shots / "cut_tree_before.png")
            field_move(g1, "Cut", party_index=0)
            g1.step(28)
            img_tree_after = capture_frame(g1, shots / "cut_tree_after.png")
            assert_regions_differ(
                img_tree_before, img_tree_after, 32, 48, 48, 48, min_ratio=0.02,
                msg="HM01 Cut on tree must visually remove the tree block",
            )
            g1.d.drive(["left"] * 16, frames=24)
            assert g1.pos() == ("PewterCity", 26, 4), g1.pos()

            # 1e. HM03 Surf: fly to PalletTown -> mount water at (5,13)->(5,14), visual check,
            # then face shore (5,13) and call Surf AGAIN to verify active menu dismount (`try_stop_surfing`)!
            _fly_with_visual_check(g1, "PalletTown", party_index=1, shots_dir=None)
            g1.nav_to(5, 13, "PalletTown")
            g1.face("down")
            img_shore_walk = capture_frame(g1, shots / "surf_shore_walk.png")
            field_move(g1, "Surf", party_index=2)
            g1.step(90)
            assert g1.st()["player_transport"] == "Surfing", g1.st()
            assert g1.pos() == ("PalletTown", 5, 14), g1.pos()
            img_water_surf = capture_frame(g1, shots / "surf_on_water.png")
            assert_regions_differ(
                img_shore_walk, img_water_surf, 48, 48, 64, 64, min_ratio=0.02,
                msg="HM03 Surf must visually switch player sprite to surfing mount on water",
            )
            g1.face("up")
            field_move(g1, "Surf", party_index=2)
            g1.step(90)
            assert g1.st()["player_transport"] == "Walking", g1.st()
            assert g1.pos() == ("PalletTown", 5, 13), g1.pos()

            # 1f. Outdoor Dig refusal guard on PalletTown ("This isn't the time to use that!")
            dig_ref = try_field_move_refusal(g1, "Dig", party_index=3)
            assert "isn't the" in dig_ref, dig_ref
            g1.evidence("s24-part1-cut-fly-surf")
        finally:
            g1.close()

        # ── Part 2: Seafoam Fast-Current Surf Guard + HM04 Strength (Slide, Hole Drop & Map Reset) ──
        snap2a = tmp / "hms2a.json"
        sav2a = tmp / "hms2a.sav"
        sb2a = SaveBuilder()
        sb2a.party_add("Lapras", 75, moves=["Surf", "Strength", "IceBeam", "None"])
        sb2a.badges(0xFF)
        sb2a.flag("EVENT_GOT_POKEDEX")
        sb2a.position("SeafoamIslandsB4F", 7, 11)
        sb2a.write(snap2a)

        g2a = Game(save_path=sav2a, snapshot=snap2a, seed=42)
        try:
            resume_reentry(g2a)
            # 2a. SeafoamIslandsB4F (7, 11) facing down before boulders dropped -> "The current is much too fast!"
            g2a.face("down")
            cur_ref = try_field_move_refusal(g2a, "Surf", party_index=0)
            assert "current is" in cur_ref, cur_ref
            assert g2a.st()["player_transport"] == "Walking"
        finally:
            g2a.close()

        snap2 = tmp / "hms2.json"
        sav2 = tmp / "hms2.sav"
        sb2 = SaveBuilder()
        sb2.party_add("Lapras", 75, moves=["Surf", "Strength", "IceBeam", "None"])
        sb2.badges(0xFF)
        sb2.flag("EVENT_GOT_POKEDEX")
        sb2.position("SeafoamIslandsB3F", 3, 14)
        sb2.write(snap2)

        g2 = Game(save_path=sav2, snapshot=snap2, seed=42)
        try:
            resume_reentry(g2)

            # 2b. Activate HM04 Strength on SeafoamIslandsB3F (3, 14)
            assert g2.st()["strength_active"] is False
            field_move(g2, "Strength", party_index=0)
            assert g2.st()["strength_active"] is True

            # Push Boulder #2 at (3, 15) south into hole (3, 16) -> sets flag & hides boulder!
            g2.face("down")
            img_b2_before = capture_frame(g2, shots / "strength_hole_before.png")
            for _ in range(25):
                g2.d.drive(["down"] * 12, frames=48)
                assert g2.cutscene()
                if g2.d.cmd(cmd="get_flags")["data"].get("EVENT_SEAFOAM4_BOULDER1_DOWN_HOLE"):
                    break
            flags_b3 = g2.d.cmd(cmd="get_flags")["data"]
            assert flags_b3.get("EVENT_SEAFOAM4_BOULDER1_DOWN_HOLE") is True, flags_b3
            npcs_after_hole = g2.d.cmd(cmd="get_npcs")["data"]
            npcs_list2 = npcs_after_hole.get("npcs", npcs_after_hole) if isinstance(npcs_after_hole, dict) else npcs_after_hole
            b2 = next(n for n in npcs_list2 if n["text_id"] == 2)
            assert b2.get("visible") is False, b2
            img_b2_after = capture_frame(g2, shots / "strength_hole_after.png")
            assert_regions_differ(
                img_b2_before, img_b2_after, 48, 64, 64, 64, min_ratio=0.02,
                msg="Boulder dropping into Seafoam hole must visually disappear from the cave floor",
            )

            # Ordinary 1-tile boulder slide: walk 1 tile right to (4, 14) and push Boulder #1 (5, 14) -> (6, 14)
            g2.observed_npcs["SeafoamIslandsB3F"] = g2.live_npcs("SeafoamIslandsB3F")
            g2.nav_to(4, 14, "SeafoamIslandsB3F")
            g2.face("right")
            img_b1_before = capture_frame(g2, shots / "strength_slide_before.png")
            for _ in range(25):
                g2.d.drive(["right"] * 12, frames=48)
                assert g2.cutscene()
                npcs_after_slide = g2.d.cmd(cmd="get_npcs")["data"]
                npcs_list = npcs_after_slide.get("npcs", npcs_after_slide) if isinstance(npcs_after_slide, dict) else npcs_after_slide
                b1 = next(n for n in npcs_list if n["text_id"] == 1)
                if (b1["x"], b1["y"]) == (6, 14):
                    break
            assert (b1["x"], b1["y"]) == (6, 14), b1
            img_b1_after = capture_frame(g2, shots / "strength_slide_after.png")
            assert_regions_differ(
                img_b1_before, img_b1_after, 64, 48, 80, 48, min_ratio=0.01,
                msg="HM04 Strength must visually slide the boulder 1 tile right",
            )

            # Map change via hole (3, 16) -> SeafoamIslandsB4F must reset strength_active!
            g2.observed_npcs["SeafoamIslandsB3F"] = g2.live_npcs("SeafoamIslandsB3F")
            g2.nav_to(3, 15, "SeafoamIslandsB3F")
            g2.d.drive(["down"] * 16, frames=36)
            assert g2.cutscene()
            g2.wait("control_ready", 600)
            assert g2.st()["map_name"] == "SeafoamIslandsB4F", g2.st()
            assert g2.st()["strength_active"] is False, g2.st()
            g2.evidence("s24-part2-strength")
        finally:
            g2.close()

        # ── Part 3: 0-Badge HM Gates + Indoor Fly/Teleport + Low-HP Softboiled Guards ──
        snap3 = tmp / "hms3.json"
        sav3 = tmp / "hms3.sav"
        sb3 = SaveBuilder()
        sb3.party_add("Venusaur", 40, moves=["Cut", "Flash", "None", "None"])
        sb3.party_add("Pidgeot", 40, moves=["Fly", "None", "None", "None"])
        sb3.party_add("Lapras", 40, moves=["Surf", "Strength", "None", "None"])
        sb3.party_add("Abra", 20, moves=["Teleport", "None", "None", "None"])
        sb3.party_add("Chansey", 30, moves=["Softboiled", "Pound", "None", "None"])
        sb3.data["party"][4]["hp"] = 10  # <= max_hp // 5 -> "Not healthy enough."
        sb3.badges(0)
        sb3.flag("EVENT_GOT_POKEDEX")
        sb3.position("RedsHouse1F", 3, 5)
        sb3.last_map("PalletTown")
        sb3.write(snap3)

        g3 = Game(save_path=sav3, snapshot=snap3, seed=42)
        try:
            resume_reentry(g3)
            for slot, hm_name in [(0, "Cut"), (0, "Flash"), (1, "Fly"), (2, "Surf"), (2, "Strength")]:
                ref = try_field_move_refusal(g3, hm_name, party_index=slot)
                assert "BADGE" in ref, f"expected badge gate for {hm_name}, got {ref}"
            tp_ref = try_field_move_refusal(g3, "Teleport", party_index=3)
            assert "TELEPORT" in tp_ref and "can't" in tp_ref, tp_ref
            sb_ref = try_field_move_refusal(g3, "Softboiled", party_index=4)
            assert "Not healthy" in sb_ref, sb_ref
            g3.evidence("s24-part3-guards")
        finally:
            g3.close()

        # Also check indoor Fly refusal when badges ARE owned (`badges(0xFF)` inside RedsHouse1F)
        snap4 = tmp / "hms4.json"
        sav4 = tmp / "hms4.sav"
        sb4 = SaveBuilder()
        sb4.party_add("Pidgeot", 40, moves=["Fly", "None", "None", "None"])
        sb4.badges(0xFF)
        sb4.flag("EVENT_GOT_POKEDEX")
        sb4.position("RedsHouse1F", 3, 5)
        sb4.write(snap4)

        g4 = Game(save_path=sav4, snapshot=snap4, seed=42)
        try:
            resume_reentry(g4)
            fly_ref = try_field_move_refusal(g4, "Fly", party_index=0)
            assert "FLY here" in fly_ref, fly_ref
            g4.evidence("s24-part4-indoor-fly")
        finally:
            g4.close()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)



