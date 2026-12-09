From Stdlib Require Import List Arith.
Import ListNotations.

(* Rows are in inode order. The suffix represents the same independently
   assembled extents, superblock, and snapshots. Each provider either returns
   every ordered content entry for that inode or refuses the transaction.
   These are logical entries; the existing encoder and Pool seal are outside
   this model. *)
Section Construction.
  Context {Row Entry : Type}.
  Variable content : Row -> option (list Entry).
  Variable metadata : Row -> list Entry.

  Fixpoint collect (rows : list Row) : option (list (list Entry)) :=
    match rows with
    | [] => Some []
    | row :: rest =>
        match content row, collect rest with
        | Some entries, Some tail => Some (entries :: tail)
        | _, _ => None
        end
    end.

  Definition separate rows suffix :=
    match collect rows with
    | Some bodies => Some (concat (map (fun p => fst p ++ metadata (snd p))
                                       (combine bodies rows)) ++ suffix)
    | None => None
    end.

  Fixpoint fused rows suffix : option (list Entry) :=
    match rows with
    | [] => Some suffix
    | row :: rest =>
        match content row, fused rest suffix with
        | Some entries, Some tail => Some (entries ++ metadata row ++ tail)
        | _, _ => None
        end
    end.

  Theorem fused_preserves_exact_order_and_refusal :
    forall rows suffix, fused rows suffix = separate rows suffix.
  Proof.
    induction rows as [|row rest IH]; intros suffix.
    - reflexivity.
    - cbn [fused]. rewrite IH. unfold separate. cbn [collect].
      destruct (content row), (collect rest); simpl; try reflexivity.
      repeat rewrite app_assoc. reflexivity.
  Qed.

  Theorem missing_content_refuses_the_whole_transaction :
    forall rows suffix row, In row rows -> content row = None ->
      fused rows suffix = None.
  Proof.
    induction rows as [|head rest IH]; intros suffix row Hin Hmissing;
      simpl in Hin; [contradiction|]. simpl. destruct Hin as [<-|Hin].
    - rewrite Hmissing. reflexivity.
    - rewrite (IH suffix row Hin Hmissing). destruct (content head); reflexivity.
  Qed.
End Construction.

(* A successful checksum/role/key comparison supplies the same inode evidence
   to both decisions. Dirty content still goes through the receipt reader;
   dirty inode metadata must still be written even if its old bytes match. *)
Definition retain_inode (dirty matched : bool) := andb (negb dirty) matched.
Definition inherit_content (dirty matched dirty_body : bool) :=
  andb (negb dirty_body) (retain_inode dirty matched).

Theorem one_comparison_preserves_both_decisions : forall dirty matched dirty_body,
  (retain_inode dirty matched, inherit_content dirty matched dirty_body) =
  (if dirty then false else matched,
   if orb dirty dirty_body then false else matched).
Proof. destruct dirty, matched, dirty_body; reflexivity. Qed.

Print Assumptions fused_preserves_exact_order_and_refusal.
Print Assumptions missing_content_refuses_the_whole_transaction.
Print Assumptions one_comparison_preserves_both_decisions.
