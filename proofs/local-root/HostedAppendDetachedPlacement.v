(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The replay exclusion includes the stop header. The detached grant includes
   both its body/receipt frames and the pages for its later inventory delta. *)
Definition contains first last n := first <= n /\ n < last.
Definition apart first last bfirst blast := (last <=? bfirst) || (blast <=? first).

Theorem positioned_grant_cannot_touch_replay first last bfirst blast n :
  apart first last bfirst blast = true ->
  ~ (contains first last n /\ contains bfirst blast n).
Proof. unfold apart, contains. rewrite orb_true_iff, !Nat.leb_le. lia. Qed.

Theorem funded_detached_birth_cannot_appear_in_append dfirst dlast afirst alast birth :
  dlast <= afirst ->
  ~ (contains dfirst dlast birth /\ contains afirst alast birth).
Proof. unfold contains. lia. Qed.

Inductive Append := Held | Posted | Joined | Fenced.
Definition placement append exact quiet disjoint vacant one_peer :=
  match append with
  | Posted => exact && quiet && disjoint && vacant && one_peer
  | Joined => quiet && disjoint && vacant
  | _ => false
  end.
Definition select_detached (append : Append) (owns_exact_grant owns_selector : bool) :=
  match append with
  | Joined => owns_exact_grant && owns_selector
  | _ => false
  end.

Theorem posted_append_grants_placement_only exact quiet disjoint vacant one_peer grant selector :
  placement Posted exact quiet disjoint vacant one_peer = true ->
  exact = true /\ quiet = true /\ disjoint = true /\ vacant = true /\ one_peer = true /\
  select_detached Posted grant selector = false.
Proof.
  cbn. rewrite !andb_true_iff. intros [[[[E Q] D] V] O].
  repeat split; assumption || reflexivity.
Qed.

Theorem detached_selection_requires_join_and_exclusive_ticket append grant selector :
  select_detached append grant selector = true ->
  append = Joined /\ grant = true /\ selector = true.
Proof. destruct append; cbn; try discriminate. rewrite andb_true_iff. auto. Qed.

Theorem fenced_append_never_releases_publication grant selector :
  select_detached Fenced grant selector = false.
Proof. reflexivity. Qed.

(* The paid ordinary cursor already includes A. Reserving detached B does
   not modify that cursor or the ordinary durable barrier's successor. *)
Definition reserve_detached (ordinary_cursor ordinary_birth detached_birth rows : nat) :=
  (ordinary_cursor, ordinary_birth, detached_birth + rows).
Theorem placement_preserves_ordinary_successor offset birth detached rows :
  reserve_detached offset birth detached rows = (offset, birth, detached + rows).
Proof. reflexivity. Qed.

Print Assumptions positioned_grant_cannot_touch_replay.
Print Assumptions funded_detached_birth_cannot_appear_in_append.
Print Assumptions posted_append_grants_placement_only.
Print Assumptions detached_selection_requires_join_and_exclusive_ticket.
Print Assumptions fenced_append_never_releases_publication.
Print Assumptions placement_preserves_ordinary_successor.
