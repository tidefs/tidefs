(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lists.List NArith.NArith Strings.String.

Definition tree_with {A} (either:A->A->A) (edited unchanged:A) :=
 either edited unchanged.
Definition link_with {A} (both:A->A->A) (next parent trees:A) :=
 both (both next parent) trees.
Section Link.
Context {Frame Digest:Type} (version:Frame->N)
 (frame_eq:forall a b:Frame,{a=b}+{a<>b})
 (digest_eq:forall a b:Digest,{a=b}+{a<>b}) (max:N).
Definition tree g old new := tree_with orb (N.eqb (version new) g)
 (if frame_eq old new then true else false).
Lemma tree_exact g a b : tree g a b=true <-> version b=g \/ a=b.
Proof. unfold tree,tree_with;rewrite orb_true_iff,N.eqb_eq;destruct (frame_eq a b);intuition congruence. Qed.
Definition checked_next previous current := ((previous <? max) && (N.succ previous =? current))%N.
Lemma checked_next_exact a b : checked_next a b=true <-> (a<max)%N /\ b=N.succ a.
Proof. unfold checked_next;rewrite andb_true_iff,N.ltb_lt,N.eqb_eq;intuition congruence. Qed.
(* The caller supplies the same three roles in order and independently checks
   decoded placements and the graph. The equality here is logical frame
   equality, excluding the physical offset and allocation incarnation. *)
Definition accepts previous current digest parent (roles:list (Frame*Frame)) :=
 link_with andb (checked_next previous current)
 (if digest_eq digest parent then true else false)
 (forallb (fun '(old,new)=>tree current old new) roles).
Theorem link_exact previous current digest parent roles :
 accepts previous current digest parent roles=true <->
 (previous<max)%N /\ current=N.succ previous /\ digest=parent /\
 forall a b, In (a,b) roles -> version b=current \/ a=b.
Proof.
 unfold accepts,link_with;rewrite !andb_true_iff,checked_next_exact,forallb_forall.
 destruct (digest_eq digest parent) as [->|D];[|intuition congruence].
 split.
 - intros [[[H G] _] R];repeat split;auto. intros a b I;apply tree_exact;exact (R (a,b) I).
 - intros (H&G&_&R);repeat split;auto. intros [a b] I;apply tree_exact;auto.
Qed.
Theorem unchanged_tree g f : tree g f f=true.
Proof. apply tree_exact;auto. Qed.
End Link.
Local Open Scope string_scope.
Definition tree_code := tree_with (fun a b=>a++" || "++b)
 "b.frame.key.version == generation.get()" "a.frame == b.frame".
Definition link_code := link_with (fun a b=>a++" && "++b)
 "a.root.stamp.generation.checked_add(1) == Some(b.root.stamp.generation)"
 "a.root.stamp.digest == b.parent"
 "follows(a.root.roots, b.root.roots, b.root.stamp.generation)".
Set Printing Width 1000.
Redirect "root-tree-follows" Eval vm_compute in tree_code.
Redirect "root-link" Eval vm_compute in link_code.
