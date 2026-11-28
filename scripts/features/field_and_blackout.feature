Feature: Field moves, cave lighting, and blackout money penalty
  Rock Tunnel loads dark until HM05 Flash illuminates it, Dig escapes a
  dungeon to the last Pokémon Center, and a total party blackout halves
  the player's non-zero money.

  Scenario: HM05 Flash illuminates Rock Tunnel and Dig escapes to the last Pokecenter
    Given a constructed save
    And the save has a Pikachu at level 35 knowing Flash and Dig
    And the save has all 8 badges
    And the save has last blackout map CeruleanCity
    And the save starts on RockTunnel1F at (15,3)
    When the game boots from the save
    Then the cave is dark
    When the player uses field move Flash
    Then the cave is lit
    When the player uses field move Dig
    Then the player is on CeruleanCity

  Scenario: a total party knockout halves non-zero money
    Given a constructed save
    And the save has a Rattata at level 2
    And the save has 5000 money
    And the save has the flag EVENT_FOLLOWED_OAK_INTO_LAB
    And the save starts on Route1 at (12,12)
    When the game boots from the save
    And a wild Beedrill at level 35 attacks
    And the player fights until the battle ends
    And the whiteout settles
    Then the player has 2500 money
    And the party is fully healed
