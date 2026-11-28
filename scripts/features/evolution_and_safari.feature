Feature: Evolution cancellation, stone evolution, and Safari Zone hunt
  Level-up evolutions open a B-button cancellation window and retry on the
  next level, evolution stones force evolution without allowing B-cancel,
  and the Safari Zone replaces standard wild battles with its 30-ball hunt.

  Scenario: pressing B during level-up evolution cancels it until the next level
    Given a constructed save
    And the save has a Bulbasaur at level 15
    And the save has 2 RARE CANDY
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,6)
    When the game boots from the save
    And the player uses RARE CANDY on party slot 0 and cancels evolution with B
    Then the party leader is level 16
    And the party contains a Bulbasaur
    When the player uses RARE CANDY on party slot 0 and lets evolution finish
    Then the party leader is level 17
    And the party contains an Ivysaur

  Scenario: an evolution stone evolves Eevee immediately and ignores B
    Given a constructed save
    And the save has an Eevee at level 25
    And the save has 1 WATER STONE
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,6)
    When the game boots from the save
    And the player uses WATER STONE on party slot 0 while pressing B
    Then the party contains a Vaporeon
    And the bag contains 0 WATER STONE
