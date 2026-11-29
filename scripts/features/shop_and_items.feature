Feature: Poké Mart commerce and field bag items
  Poké Mart clerks charge full price on purchases and pay half price on
  sales, Repel arms 100 encounter-blocking steps, and Escape Rope warps out
  of dungeons to the last blackout town.

  Scenario: Poké Mart clerk sells Poké Balls and buys back Potions at half price
    Given a constructed save
    And the save has a Pikachu at level 25 knowing Thunderbolt and QuickAttack
    And the save has 1000 money
    And the save has 2 POTION
    And the save has the flag EVENT_GOT_POKEDEX
    And the save has the flag EVENT_GOT_OAKS_PARCEL
    And the save has the flag EVENT_OAK_GOT_PARCEL
    And the save starts on ViridianMart at (2,5)
    When the game boots from the save
    And the player buys 2 POKE_BALL at stock slot 0 from the clerk
    Then the player has 600 money
    And the bag contains 2 POKE_BALL
    When the player sells POTION to the clerk
    Then the player has 900 money
    And the bag contains 0 POTION

  Scenario: Repel arms 100 steps and Escape Rope warps out of Digletts Cave
    Given a constructed save
    And the save has a Lapras at level 50 knowing Surf and IceBeam
    And the save has 1 REPEL
    And the save has 1 ESCAPE_ROPE
    And the save has last blackout map ViridianCity
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on DiglettsCave at (5,5)
    When the game boots from the save
    And the player uses bag item REPEL on the field
    Then Repel steps remaining is 100
    And the bag contains 0 REPEL
    When the player uses bag item ESCAPE_ROPE on the field
    Then the player is on ViridianCity
    And the bag contains 0 ESCAPE_ROPE
