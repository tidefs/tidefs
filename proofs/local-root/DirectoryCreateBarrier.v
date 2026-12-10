From Stdlib Require Import Bool List PeanoNat.
Import ListNotations.

(* The queued prefix is local to the serialized filesystem owner. A create
   queued for the synced directory is already applied to the live state;
   its normal create reply did not promise durability. The unchanged
   commit must validate and seal that live state before replying to fsync. *)
Inductive Intent := Create (parent : nat) | Other.

Definition for_directory dir intent :=
  match intent with
  | Create parent => Nat.eqb parent dir
  | Other => false
  end.

Definition direct_root dir requires_reopen log_device head_published queue :=
  match queue with
  | [] => false
  | _ => negb (requires_reopen || log_device || head_published) &&
         forallb (for_directory dir) queue
  end.

Theorem direct_root_owns_only_volatile_creates dir fenced device head queue :
  direct_root dir fenced device head queue = true ->
  fenced = false /\ device = false /\ head = false /\ queue <> [] /\
  Forall (fun entry => entry = Create dir) queue.
Proof.
  destruct queue as [|entry tail]; simpl; [discriminate|].
  destruct fenced, device, head; try discriminate.
  intros H. repeat split; try discriminate.
  change (forallb (for_directory dir) (entry :: tail) = true) in H.
  apply Forall_forall. intros candidate Hin.
  rewrite forallb_forall in H. specialize (H candidate Hin).
  destruct candidate as [parent|]; simpl in H; try discriminate.
  apply Nat.eqb_eq in H. now subst.
Qed.

(* Trimming or selective removal can reset the visible flushed count, but
   does not recycle entry IDs. A complete unflushed prefix must also start
   from the zero cursor of a cleared log. *)
Definition untouched_prefix (next_id : nat) (queue : list Intent) :=
  Nat.eqb next_id (length queue).

Theorem removed_prefix_refuses next_id queue :
  length queue < next_id -> untouched_prefix next_id queue = false.
Proof. intros H. unfold untouched_prefix. apply Nat.eqb_neq. symmetry. now apply Nat.lt_neq. Qed.

Section Publication.
  Context {Image : Type}.
  Variables predecessor successor : Image.
  (* Seal success includes receipt selection and checked root readback.
     An error at the final barrier cannot acknowledge fsync. *)
  Inductive DirectCut : Image -> bool -> bool -> Prop :=
    | before_selection : DirectCut predecessor false false
    | selection_without_reply : DirectCut successor false false
    | final_barrier_failure : DirectCut successor false true
    | successful_barrier : DirectCut successor true false.

  Theorem ack_requires_successor observed ack fenced :
    DirectCut observed ack fenced -> ack = true -> observed = successor.
  Proof. intros H E. inversion H; subst; congruence. Qed.

  Theorem uncertain_reply_is_fenced : DirectCut successor false true.
  Proof. apply final_barrier_failure. Qed.
End Publication.

Print Assumptions direct_root_owns_only_volatile_creates.
Print Assumptions ack_requires_successor.
