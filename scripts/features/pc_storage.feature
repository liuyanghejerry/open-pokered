Feature: PC storage, overflow transfer, and deposit guards
  Bill's PC and the battle capture pipeline share the 20-mon active box:
  captures with a full party overflow into the active box, a full active
  box refuses Poké Ball throws up front, and Bill's PC refuses to deposit
  the player's last Pokémon.

  Scenario: a seventh caught Pokemon transfers to Bill's PC when the party is full
    Given a constructed save
    And the save has 6 party Pokemon of Pikachu at level 20
    And the save has 1 MASTER BALL
    And the save has the flag EVENT_MET_BILL
    And the save starts on PewterPokecenter at (13,4)
    When the game boots from the save
    And a wild Pidgey at level 3 attacks
    And the player uses MASTER BALL from the battle bag
    Then the party has 6 Pokemon
    And the active PC box has 1 Pokemon
    And the active PC box contains Pidgey

  Scenario: a full active PC box blocks throwing Poke Balls when the party is full
    Given a constructed save
    And the save has 6 party Pokemon of Pikachu at level 20
    And the save has 20 boxed Caterpie at level 3
    And the save has 1 MASTER BALL
    And the save starts on PewterPokecenter at (13,4)
    When the game boots from the save
    And a wild Rattata at level 3 attacks
    And the player attempts to use MASTER BALL on a full box and runs
    Then the bag contains 1 MASTER BALL
    And the active PC box has 20 Pokemon

  Scenario: Bill's PC refuses to deposit the player's last Pokemon
    Given a constructed save
    And the save has a Bulbasaur at level 10
    And the save has the flag EVENT_MET_BILL
    And the save starts on PewterPokecenter at (13,4)
    When the game boots from the save
    And the player attempts to deposit from Bill's PC
    Then the party has 1 Pokemon
    And the active PC box has 0 Pokemon
