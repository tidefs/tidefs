(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import MixedMirrorTail.
Import ListNotations.

(* One local queue sends this ordered sequence for every complete write.
   The trace must separately show one thread, no drops, exact count, and
   registration on the reviewed ELF. This model does not prove capture. *)
Inductive kind := BeginWrite | BeginCheckpoint | EndCheckpoint | EndWrite.
Definition event := (kind * nat)%type.
Record call := Call { outer_start : nat; inner_start : nat;
                      inner_end : nat; outer_end : nat }.
Definition well_nested c := outer_start c <= inner_start c <= inner_end c /\
                            inner_end c <= outer_end c.
Fixpoint read_calls (events : list event) : option (list call) :=
  match events with
  | [] => Some []
  | (BeginWrite,a)::(BeginCheckpoint,b)::(EndCheckpoint,c)::(EndWrite,d)::rest =>
      if (a <=? b) && (b <=? c) && (c <=? d) then
        option_map (cons (Call a b c d)) (read_calls rest)
      else None
  | _ => None
  end.

Theorem complete_calls_are_nested events calls :
  read_calls events = Some calls -> Forall well_nested calls.
Proof.
  revert events calls. fix IH 1. intro events. destruct events as [|[a i] tail].
  - simpl. intros calls H. inversion H. constructor.
  - destruct a; try (intros; discriminate).
    destruct tail as [|[b j] tail]; try (intros; discriminate).
    destruct b; try (intros; discriminate).
    destruct tail as [|[c k] tail]; try (intros; discriminate).
    destruct c; try (intros; discriminate).
    destruct tail as [|[d l] rest]; try (intros; discriminate).
    destruct d; try (intros; discriminate).
    intros calls.
    change ((if (i <=? j) && (j <=? k) && (k <=? l) then
        option_map (cons (Call i j k l)) (read_calls rest) else None) = Some calls ->
        Forall well_nested calls).
    destruct ((i <=? j) && (j <=? k) && (k <=? l)) eqn:H; try discriminate.
    destruct (read_calls rest) eqn:R; try discriminate.
    intro C. inversion C; subst calls. constructor.
    + repeat rewrite andb_true_iff in H. destruct H as [[A B] D].
      apply Nat.leb_le in A,B,D. unfold well_nested. cbn. lia.
    + now apply (IH rest).
Qed.

Definition backend cut c := after cut (outer_start c) (outer_end c).
Definition checkpoint cut c := after cut (inner_start c) (inner_end c).

Theorem clipped_checkpoint_fits_backend cut c :
  well_nested c -> checkpoint cut c <= backend cut c.
Proof. unfold well_nested, checkpoint, backend, after. lia. Qed.

Theorem all_clipped_checkpoint_time_fits_backend cut calls :
  Forall well_nested calls ->
  fold_right (fun c n => checkpoint cut c + n) 0 calls <=
  fold_right (fun c n => backend cut c + n) 0 calls.
Proof.
  induction 1; simpl; [lia|].
  pose proof (clipped_checkpoint_fits_backend cut x H). lia.
Qed.

Example missing_or_wrong_return_does_not_count :
  read_calls [(BeginWrite,1);(BeginCheckpoint,2);(EndWrite,3)] = None /\
  read_calls [(BeginWrite,1);(BeginCheckpoint,3);(EndCheckpoint,2);(EndWrite,4)] = None.
Proof. split; reflexivity. Qed.

Print Assumptions complete_calls_are_nested.
Print Assumptions clipped_checkpoint_fits_backend.
Print Assumptions all_clipped_checkpoint_time_fits_backend.
Print Assumptions missing_or_wrong_return_does_not_count.
