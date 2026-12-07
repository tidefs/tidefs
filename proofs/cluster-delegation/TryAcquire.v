(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder Reservations.
(* One authenticated scope/leaf; hist is the latest consumed attempt and its
   immutable intention/outcome. The table changes independently through recall,
   return and other holders' requests. A receipt alone is not current authority. *)
Record hist := Hist { high:nat; intent:mode; ticket_out:option grant }.
Inductive answer := Granted (t:grant) | Busy | Stale.
Definition same_mode a b := match a,b with Read,Read | Write,Write => true | _,_ => false end.
Definition live b who t := existsb (fun r => exact who (serial t) r && negb (closing r)) (rows b).
Definition cached h b who n m := if (n =? high h) && same_mode m (intent h) then
 match ticket_out h with None=>Busy | Some t=>if live b who t then Granted t else Stale end else Stale.
Record result := Res { ledger:hist; table:book; reply:answer }.
Definition attempt b who h n m queued := if n =? S (high h) then
 match (if queued:bool then None else acquire b who m) with
 | Some (b',t)=>Res (Hist n m (Some t)) b' (Granted t)
 | None=>Res (Hist n m None) b Busy end else Res h b (cached h b who n m).
Theorem old_attempt_never_issues b who h n m queued : n<=high h ->
 ledger (attempt b who h n m queued)=h /\ table (attempt b who h n m queued)=b.
Proof. intro H. unfold attempt. destruct (Nat.eqb_spec n (S (high h))); simpl; intuition lia. Qed.
Theorem retry_grant_requires_live_row b who h n m queued t : n<=high h ->
 reply (attempt b who h n m queued)=Granted t -> exists r, In r (rows b) /\
 owner r=who /\ serial(issued r)=serial t /\ closing r=false.
Proof. intros H. unfold attempt. destruct (Nat.eqb_spec n (S (high h))); [lia|]. simpl. unfold cached.
 destruct (_ && _); [|discriminate]. destruct (ticket_out h) as [g|]; [|discriminate].
 destruct (live b who g) eqn:E; [|discriminate]. intros [= <-]. unfold live in E.
 apply existsb_exists in E as (r & I & M). apply andb_true_iff in M as [K C].
 unfold exact in K. apply andb_true_iff in K as [A B]. apply Nat.eqb_eq in A,B. apply negb_true_iff in C.
 exists r; intuition congruence. Qed.
Theorem try_respects_exclusion b who h n m queued : safe (rows b) ->
 safe (rows (table (attempt b who h n m queued))).
Proof. intro H. unfold attempt. destruct (_ =? _); [|exact H]. destruct queued; [exact H|].
 pose proof (safe_step b (Acquire who m) H) as K. simpl in K. destruct (acquire b who m) as [[b' t]|]; assumption. Qed.
