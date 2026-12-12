(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
Import ListNotations.

(* The parsed graph is from one authenticated transaction under retained
   custody. Edge identity includes the parent's and child's inode identities.
   This model assumes checked wire and receipt reads; it does not prove them. *)
Section Namespace.
Context {Inode : Type}.
Variable root : Inode.
Variable parent : Inode -> option Inode.
Variable depth : Inode -> nat.
Variable allocated : Inode -> Prop.
Variable edge : Inode -> Inode -> Prop.

Inductive reachable : Inode -> Prop :=
| ReachRoot : reachable root
| ReachChild : forall p i, reachable p -> edge p i -> reachable i.

Definition rooted_directory i :=
  i = root \/ exists p, parent i = Some p /\ allocated p /\
    edge p i /\ depth p < depth i.

(* A unique parent is not sufficient: an isolated cycle can meet all local
   link-count checks. A rooted walk, or decreasing parent depth, is required. *)
Theorem checked_parent_chain_reaches_root :
  (forall i, allocated i -> rooted_directory i) ->
  forall i, allocated i -> reachable i.
Proof.
  intros Checked.
  assert (Walk : forall n i, depth i <= n -> allocated i -> reachable i).
  { induction n as [|n IH]; intros i Bound Allocated;
      destruct (Checked i Allocated) as [-> | (p & P & A & E & D)].
    - apply ReachRoot.
    - lia.
    - apply ReachRoot.
    - apply (ReachChild p i); [apply IH; [lia | exact A] | exact E]. }
  intros i A. now apply (Walk (depth i)).
Qed.

Definition admit_graph {Graph : Type} (intent_empty : bool)
    (checked : option Graph) := if intent_empty then checked else None.

Theorem unsettled_intent_never_exposes_graph {Graph : Type} (g : option Graph) :
  admit_graph false g = None.
Proof. reflexivity. Qed.

Theorem admitted_graph_is_checked {Graph : Type} settled (g : option Graph) graph :
  admit_graph settled g = Some graph -> settled = true /\ g = Some graph.
Proof. now destruct settled; simpl; [auto | discriminate]. Qed.
End Namespace.
