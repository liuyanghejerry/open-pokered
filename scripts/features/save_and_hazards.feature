Feature: Overworld poison blackout and 4-button soft reset
  Poisoned Pokémon lose 1 HP every 4 overworld steps and trigger a money-
  halving blackout when the last party member faints, and holding
  A+B+Start+Select resets to the title screen without corrupting saved SRAM.

  Scenario: Overworld poison faints the last Pokémon and halves money on blackout
    Given a constructed save
    And the save has a Pikachu at level 20 knowing Thunderbolt and QuickAttack
    And party slot 0 has 1 current hp
    And party slot 0 is poisoned
    And the save has 3001 money
    And the save has last blackout map ViridianCity
    And the save has the flag EVENT_GOT_POKEDEX
    And the save starts on PalletTown at (5,6)
    When the game boots from the save
    And the player walks 6 poison steps until blackout
    Then the player is on ViridianCity
    And the player has 1500 money
    And the party is fully healed

  Scenario: Holding A+B+Start+Select triggers soft reset and CONTINUE restores saved position
    Given a booted game
    When the player saves the game
    And the player walks out of the house
    Then the player is on PalletTown
    When the player holds A+B+Start+Select to soft reset
    And the player resumes CONTINUE after soft reset
    Then the player is on RedsHouse2F
    And the player is at (3,6)
