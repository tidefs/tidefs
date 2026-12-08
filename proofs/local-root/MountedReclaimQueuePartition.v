From Stdlib Require Import Lists.List Logic.Classical_Prop.
Import ListNotations.

(* The selector is the exact receipt-selected canonical root. Unselected
   durable page records cannot make additions visible; a selected index
   without all its exact pages refuses. The model assumes those read and
   selector contracts; it does not prove a Rust or raw media implementation. *)
Section Publish.
Variable Entry : Type.
Variable old next : list Entry.
Variable completed : Entry -> Prop.
Hypothesis removal_implies_completion : forall e,
  In e old -> ~ In e next -> completed e.

Definition recover (selected all_pages_exact : bool) : option (list Entry) :=
  if selected then if all_pages_exact then Some next else None else Some old.

Theorem unselected_pages_cannot_change_recovery : forall exact,
  recover false exact = Some old.
Proof. reflexivity. Qed.

Theorem selected_missing_dependency_refuses : recover true false = None.
Proof. reflexivity. Qed.

Theorem recovered_queue_keeps_unfinished_predecessor : forall s exact entries e,
  recover s exact = Some entries -> In e old -> ~ completed e -> In e entries.
Proof.
  intros [] [] entries e H Hold Hunfinished; inversion H; subst; auto;
    destruct (classic (In e next)) as [Hin|Hout]; auto;
    exfalso; apply Hunfinished; now apply removal_implies_completion.
Qed.

Theorem acknowledged_publication_has_exact_entries : recover true true = Some next.
Proof. reflexivity. Qed.
End Publish.
