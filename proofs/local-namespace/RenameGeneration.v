(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import Rename RenameEffects.
(* The writer has passed its ownership check. No successor exists once the
   admitted generation is the greatest encodable generation. Staging changes
   only a private map; this model ends at submission, not durable I/O. *)
Inductive route (I:Type) := Return (answer:outcome I) | NeedRevision (victim:option I).
Arguments Return {I}. Arguments NeedRevision {I}.
Definition schedule {I} (o:outcome I) := match o with
| Publish v=>NeedRevision v | _=>Return o end.
Inductive decision (I G:Type) := Done (answer:outcome I) | Exhausted | Submit (g:G) (victim:option I).
Arguments Done {I G}. Arguments Exhausted {I G}. Arguments Submit {I G}.
Definition finish {I G} (o:outcome I) (next:option G) : decision I G :=
  match schedule o with Return a=>Done a | NeedRevision v=>match next with
  | None=>Exhausted | Some g=>Submit g v end end.
Theorem exhaustion_exact {I G} (o:outcome I) (next:option G):
 finish o next=Exhausted <-> next=None /\ exists v,o=Publish v.
Proof.
  split.
  - destruct o,next; simpl; intro H; try discriminate; eauto.
  - intros [-> [v ->]]. reflexivity.
Qed.
Theorem submits_exact {I G} (o:outcome I) next (g:G) v:
 finish o next=Submit g v <-> o=Publish v /\ next=Some g.
Proof. destruct o,next; cbn; split; intros H; try discriminate; try (destruct H; congruence); inversion H; auto. Qed.
Theorem aliases_at_limit {I G} (s:I) mode_decision a :
 allowed mode_decision s (Some s) a -> @finish I G (expected a (Some s)) None =
 Done (match mode_decision with NoReplace=>AlreadyExists | _=>NoChange end).
Proof. intro H. inversion H; subst; cbn; try congruence. destruct mode_decision; cbn; congruence. Qed.

(* Select the receipt only for a staged, revision-admitted publication. *)
Inductive publication := Names | OppositeNames.
Definition target (m:mode) := match m with Exchange=>OppositeNames | _=>Names end.
Definition submitted {I G} m (o:outcome I) (next:option G) :=
 match finish o next with Submit g v=>Some (target m,g,v) | _=>None end.
Theorem exchange_submission_exact {I G} m (o:outcome I) next (g:G) v :
 submitted m o next=Some(OppositeNames,g,v) <-> m=Exchange /\ o=Publish v /\ next=Some g.
Proof. split.
 - unfold submitted;destruct (finish o next) eqn:F;try discriminate;destruct m;cbn;try discriminate.
   intros [= <- <-];split;[reflexivity|now apply submits_exact in F].
 - intros [-> [-> ->]];reflexivity. Qed.
Theorem move_submission_exact {I G} m (o:outcome I) next (g:G) v :
 submitted m o next=Some(Names,g,v) <-> (m=Replace \/ m=NoReplace) /\ o=Publish v /\ next=Some g.
Proof. split.
 - unfold submitted;destruct (finish o next) eqn:F;try discriminate;destruct m;cbn;try discriminate;
   intros [= <- <-];apply submits_exact in F;intuition.
 - intros [M [-> ->]];destruct M as [M|M];subst m;reflexivity. Qed.
