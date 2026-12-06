(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import ExpectedRoot DatasetSelection.
Import ListNotations.
Section Export.
Context {Digest Id F V:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
(* The stamp and catalog are projections of a single recovered view. There is
   no catalog supplied independently to the volume selector. None records a
   refused root, not a catalog error and not a takeover. *)
Definition view := ((nat*Digest)*(Id->option(row F V)))%type.
Definition choose floor want (verified:option view) id := match verified with
 | Some (stamp,c) => if admit same floor want (Some stamp)
   then Some (mount Edit (option_map for_volume (c id))) else None
 | None=>None end.
Theorem geometry_exact floor want verified id cap : choose floor want verified id=Some([StartTakeover],Allow cap) <->
 exists g d c, verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Volume cap).
Proof. destruct verified as [[[g d] c]|];unfold choose.
 - destruct (admit _ _ _ _) eqn:E.
   + apply (admits_only_selected same equality) in E as (g' & d' & [= <- <-] & G & D).
     split;[intros [= H];apply export_exact in H;exists g,d,c;auto|].
     intros (g' & d' & c' & [= <- <- <-] & _ & _ & H). now rewrite (proj2 (export_exact c id cap) H).
   + split;[discriminate|intros (g' & d' & c' & [= <- <- <-] & G & D & _)].
     assert (H:admit same floor want (Some(g,d))=true) by (apply (admits_only_selected same equality);exists g,d;auto). congruence.
 - split;[discriminate|intros (? & ? & ? & H & _);discriminate]. Qed.
End Export.
