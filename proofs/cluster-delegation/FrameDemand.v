(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Bool.
Require Import Holder CachePublish.
(* Local map and cache are distinct. A selector designates an ordinal, not a
   self-authorizing digest. Context fields stand for injectively bound identities
   after TLS peer authentication; cryptographic implementation is not modeled. *)
Record demand_context := Demand { pair_id:nat; ord:nat; frame_id:nat }.
Definition select_frame h g root view (local_map:nat->option nat) (cached:nat->bool)
 (limit local_pair requested:nat) (c:demand_context) :=
 match local_map requested with None=>None | Some f=>
 if (requested <? limit) && (pair_id c =? local_pair) && (ord c =? requested) &&
    (frame_id c =? f) && cached f && publishable h g root view then Some f else None end.
Theorem demand_exact h g root view m cached limit p n c f :
 select_frame h g root view m cached limit p n c=Some f <->
 m n=Some f /\ n<limit /\ pair_id c=p /\ ord c=n /\ frame_id c=f /\
 cached f=true /\ publishable h g root view=true.
Proof. unfold select_frame. destruct (m n) as [v|]; [|intuition congruence].
 destruct (_ && _) eqn:E.
 - repeat rewrite andb_true_iff in E. rewrite Nat.ltb_lt,!Nat.eqb_eq in E.
   split; [intros [= <-];tauto|intros [[= <-] _];reflexivity].
 - split; [discriminate|]. intros [[= <-] [L [P [O [F [C G]]]]]].
   apply Nat.ltb_lt in L. rewrite P,O,F,!Nat.eqb_refl,C,G,L in E. discriminate. Qed.
Theorem recalled_demand_refused h closed g root view es m cache limit p n c : g<=closed ->
 select_frame (run es (recall h closed)) g root view m cache limit p n c=None.
Proof. intros L. unfold select_frame. destruct (m n); auto.
 now rewrite (recalled_fill_cannot_publish h closed g root view es L),andb_false_r. Qed.
