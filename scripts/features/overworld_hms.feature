Feature: Overworld HM moves and field-move guards
  HM03 Surf transitions between shore and water via the party menu, HM04
  Strength activates boulder pushing until a map change resets it, and
  badge, terrain, and HP gates refuse invalid field-move uses on the party
  screen without leaking onto the field.

  Scenario: HM03 Surf mounts water from shore and dismounts back onto land
    Given a constructed save
    And the save has a Lapras at level 45 knowing Surf and IceBeam
    And the save has all 8 badges
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,13)
    When the game boots from the save
    And the player faces down
    And the player uses field move Surf
    Then the player transport is Surfing
    And the player is at (5,14)
    When the player faces up
    And the player uses field move Surf
    Then the player transport is Walking
    And the player is at (5,13)

  Scenario: HM04 Strength drops a Seafoam boulder into a hole and resets on warp
    Given a constructed save
    And the save has a Lapras at level 75 knowing Strength and Surf
    And the save has all 8 badges
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on SeafoamIslandsB3F at (3,14)
    When the game boots from the save
    Then Strength is inactive
    When the player faces down
    And the player uses field move Strength
    Then Strength is active
    When the player pushes boulder 2 to (3,16) for EVENT_SEAFOAM4_BOULDER1_DOWN_HOLE
    Then the flag EVENT_SEAFOAM4_BOULDER1_DOWN_HOLE is set
    When the player steps into the Seafoam hole at (3,16)
    Then the player is on SeafoamIslandsB4F
    And Strength is inactive

  Scenario: Field moves enforce badge, indoor terrain, and low-HP guards
    Given a constructed save
    And the save has a Venusaur at level 40 knowing Cut and Flash
    And the save has a Pidgeot at level 40 knowing Fly and WingAttack
    And the save has an Abra at level 20 knowing Teleport and Dig
    And the save has a Chansey at level 30 knowing Softboiled and Pound
    And party slot 3 has 10 current hp
    And the save has 0 badges
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on RedsHouse1F at (3,5)
    When the game boots from the save
    And the player tries field move Cut on slot 0 and sees refusal BADGE
    And the player tries field move Fly on slot 1 and sees refusal BADGE
    And the player tries field move Teleport on slot 2 and sees refusal TELEPORT
    And the player tries field move Softboiled on slot 3 and sees refusal Not healthy
    Then the screen is overworld
    And the player is on RedsHouse1F
