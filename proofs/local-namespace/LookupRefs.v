(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.
Require Import PinSweep.

(* One session, one inode. cap itself is the irrevocably saturated sentinel,
   not a finite count from which a FORGET can be subtracted. *)
Inductive operation := EntryReply | Forget.
Inductive word_expr := Current | SatIncrement | SatSubtract | IfSaturated (yes no : word_expr).
Definition lower_count op := match op with EntryReply => SatIncrement
  | Forget => IfSaturated Current SatSubtract end.
Fixpoint eval_word cap current n e := match e with
  | Current => current | SatIncrement => Nat.min cap (S current)
  | SatSubtract => current - n
  | IfSaturated y z => if Nat.eqb current cap then eval_word cap current n y else eval_word cap current n z end.
Definition update cap current op n := eval_word cap current n (lower_count op).
Theorem saturation_sticky cap op n : update cap cap op n = cap.
Proof. destruct op; cbn [update lower_count eval_word]; [lia|rewrite Nat.eqb_refl; reflexivity]. Qed.

(* live is the number of references still owned by the kernel; pending is the
   number relinquished but not yet reported; lost counts entry replies charged
   locally but never acquired. Forget may report fewer than all pending refs. *)
Inductive history (cap : nat) : nat -> nat -> nat -> nat -> Prop :=
| Empty : history cap 0 0 0 0
| Receive w live pending lost : history cap w live pending lost ->
    history cap (update cap w EntryReply 0) (S live) pending lost
| LoseReply w live pending lost : history cap w live pending lost ->
    history cap (update cap w EntryReply 0) live pending (S lost)
| Relinquish w live pending lost n : history cap w live pending lost -> n <= live ->
    history cap w (live-n) (pending+n) lost
| Notify w live pending lost n : history cap w live pending lost -> n <= pending ->
    history cap (update cap w Forget n) live (pending-n) lost.

Theorem accounted cap w live pending lost : history cap w live pending lost ->
  w <= cap /\ (w = cap \/ w = live + pending + lost).
Proof.
  intro H; induction H; cbn [update lower_count eval_word] in *; try lia.
  destruct (w =? cap) eqn:E; [apply Nat.eqb_eq in E|apply Nat.eqb_neq in E]; lia.
Qed.
Theorem absent_quiescent cap w live pending lost : 0 < cap -> history cap w live pending lost ->
  w = 0 -> live = 0 /\ pending = 0 /\ lost = 0.
Proof. intros C H Z; pose proof (accounted _ _ _ _ _ H); lia. Qed.
Corollary live_protected cap w live pending lost linked opened : 0 < cap ->
  history cap w live pending lost -> 0 < live -> protect linked (negb (w =? 0)) opened = true.
Proof. intros C H L. apply protect_exact. right; left. destruct w; [|reflexivity].
  pose proof (absent_quiescent _ _ _ _ _ C H eq_refl); lia. Qed.

(* Sparse map: absent decodes as zero. A zero result is removed, never kept
   as a spurious present key. This matches the key-presence check in the sweep. *)
Definition encode w := if Nat.eqb w 0 then None else Some w.
Definition decode (slot : option nat) := match slot with None => 0 | Some w => w end.
Theorem slot_exact w : decode (encode w) = w /\ (encode w <> None <-> w <> 0).
Proof. destruct w; unfold encode; cbn; intuition congruence. Qed.
Section Map.
Context {Inode : Type}.
Variable eq_id : forall x y : Inode, {x=y}+{x<>y}.
Definition account_at cap (m : Inode -> option nat) i op n q := if eq_id q i then
  encode (update cap (decode (m i)) op n) else m q.
Theorem map_refines cap m i op n :
  decode (account_at cap m i op n i) = update cap (decode (m i)) op n /\
  (account_at cap m i op n i <> None <-> update cap (decode (m i)) op n <> 0) /\
  forall q, q <> i -> account_at cap m i op n q = m q.
Proof. unfold account_at; destruct (eq_id i i); [|contradiction].
  pose proof (slot_exact (update cap (decode (m i)) op n)); split; [tauto|].
  split; [tauto|]. intros q N; destruct (eq_id q i); congruence.
Qed.
End Map.
