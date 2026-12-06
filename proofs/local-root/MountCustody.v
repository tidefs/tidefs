(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import InspectedDataset DatasetSelection.
Import ListNotations.
Section Custody.
Context {Digest Id F V:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
(* Abstract the state reported by shared/exclusive member locking. The caller
   supplies one verified root and catalog from inside the acquired lock. *)
Inductive holding := Available | Readers | Writer.
Definition compatible h m := match h,m with
 | Available,_ | Readers,View => true | _,_ => false end.
Definition attempt h m floor digest (v:option (@view Digest Id F V)) id :=
 if compatible h m then inspected same floor (Some digest) v
    (fun c=>mount m (option_map for_filesystem (c id))) else None.
Theorem host_admits_exact h m floor digest v id obj :
 attempt h m floor digest v id = Some ([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow obj) <->
 compatible h m=true /\ exists g c, v=Some((g,digest),c) /\ floor<=g /\ c id=Some(Filesystem false obj).
Proof. unfold attempt;destruct (compatible h m);[|split;[discriminate|intros [H _];discriminate]].
 rewrite (mount_exact same equality). split.
 - intros (g & d & c & R & G & [H|H] & Fv);[discriminate|injection H as <-]. eauto 8.
 - intros (_ & g & c & R & G & Fv);eauto 9. Qed.
Theorem reader_excludes_writer m floor digest v id :
 attempt Readers Edit floor digest v id=None /\ attempt Writer m floor digest v id=None.
Proof. destruct m;split;reflexivity. Qed.
Theorem stale_after_release m floor d old g (c:@catalog Id F V) id : old<>d ->
 attempt Available m floor old (Some((g,d),c)) id=None.
Proof. intros H;cbn [attempt compatible inspected]. destruct (ExpectedRoot.admit _ _ _ _) eqn:E;auto.
 apply (ExpectedRoot.admits_only_selected same equality) in E as (? & ? & [= <- <-] & _ & [DW|DW]);congruence. Qed.
End Custody.
