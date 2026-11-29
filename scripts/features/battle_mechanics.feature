Feature: Gen I battle Substitute and Transform mechanics
  Substitute sacrifices a quarter of max HP to raise a decoy doll that
  absorbs incoming attacks, and Ditto's Transform copies the target's
  moveset at 5 PP during battle before reverting afterward.

  Scenario: Substitute raises an active decoy doll in battle
    Given a constructed save
    And the save has a Snorlax at level 40 knowing Substitute and BodySlam
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,6)
    When the game boots from the save
    And a wild Machop at level 20 attacks
    And the player uses battle move slot 0
    Then the player has an active Substitute doll
    When the player uses battle move slot 1
    Then the screen is overworld

  Scenario: Ditto Transform copies moves at 5 PP and reverts after fleeing
    Given a constructed save
    And the save has a Ditto at level 60 knowing Transform and None
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,6)
    When the game boots from the save
    And a wild Kadabra at level 25 attacks
    And the player uses battle move slot 0
    Then the player is transformed with 5 PP per copied move
    When the player runs from the battle
    Then the screen is overworld
    And party slot 0 knows only Transform
