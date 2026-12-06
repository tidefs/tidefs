(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List.
Require HeldRoot.
Import ListNotations.
Definition complete {T} (both:T->T->T) first exact empty frontier :=
 both first (both exact (both empty frontier)).
Section Receipt.
Context {Record Dataset:Type} (same:Record->Record->bool)
 (eqv:forall a b,same a b=true <-> a=b) (mirror:Record->option Record)
 (generation:Record->nat) (next:Record->Record) (graph:Record->option(list Dataset*nat)).
Variables (want:Record) (cursor formatted_end:nat).
(* want comprises the label receipt and the three placements passed to publication.
   The reader's held record can differ from want; neither a cached record nor
   an independently recoverable single copy is sufficient. *)
Definition receipt held rs := match HeldRoot.owner_tip same mirror next true held rs with
 |None=>None | Some r=>match HeldRoot.at_cursor cursor (graph r) with None=>None |Some rows=>
 if complete andb (Nat.eqb (generation want) 1) (same r want)
 (match rows with []=>true | _=>false end) (Nat.eqb cursor formatted_end) then Some want else None end end.
Theorem receipt_exact held rs r : receipt held rs=Some r <-> r=want /\ generation want=1 /\ held=want /\ rs=[want] /\ mirror want=Some want /\ graph want=Some([],formatted_end) /\ cursor=formatted_end.
Proof. unfold receipt;split.
 - destruct (HeldRoot.owner_tip same mirror next true held rs) as [o|] eqn:O;[|discriminate].
   destruct (HeldRoot.at_cursor cursor (graph o)) as [rows|] eqn:G;[|discriminate].
   destruct (complete _ _ _ _ _) eqn:C;[|discriminate]. intros [= <-].
   unfold complete in C;rewrite !andb_true_iff,!Nat.eqb_eq,eqv in C.
   destruct C as (F&->&E&->);destruct rows;[|discriminate]. apply HeldRoot.cursor_exact in G.
   apply (HeldRoot.genesis_exact same eqv) in O as (-> & <- & M);auto 9.
 - intros (->&F&->&->&M&G&->).
   rewrite (proj2 (HeldRoot.genesis_exact same eqv mirror next _ _ _) (conj eq_refl (conj eq_refl M))).
   rewrite (proj2 (HeldRoot.cursor_exact _ _ _) G). unfold complete;rewrite F,!Nat.eqb_refl,(proj2 (eqv _ _) eq_refl);reflexivity. Qed.
End Receipt.
