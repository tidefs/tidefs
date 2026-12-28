(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* The number of objects changes the price and the Store format bound,
   never the return discipline. An exact write terminal, even an error,
   frees the port, not the physical hold or any member of the group. *)
Inductive stage := Sent | Held (success : bool) | Selecting | Joined.
Definition port (s : stage) := match s with Sent => true | _ => false end.
Definition paid (n : nat) s := match s with Joined => 0 | _ => n end.
Definition collect s (ready ok : bool) := match s with
  | Sent => if ready then Held ok else Sent
  | _ => s end.
Definition authorize s (free : bool) := match s with
  | Held true => if free then Selecting else s
  | _ => s end.
Theorem release_port n ok : port (collect Sent true ok) = false /\ paid n (collect Sent true ok) = n.
Proof. split; reflexivity. Qed.
Theorem no_lost_error r ok free : authorize (collect (Held false) r ok) free = Held false.
Proof. reflexivity. Qed.
Theorem no_early_join n r ok free : paid n (authorize (collect Sent r ok) free) = n.
Proof. destruct r, ok, free; reflexivity. Qed.
Theorem one_delta leaves parents limit : leaves + parents <= limit / 2 ->
  2 * leaves + 2 * parents <= limit.
Proof.
  pose proof (Nat.div_mod limit 2 ltac:(discriminate)) as Hdiv.
  lia.
Qed.
Print Assumptions release_port.
Print Assumptions no_lost_error.
Print Assumptions no_early_join.
Print Assumptions one_delta.

(* Only a pre-effect refusal can choose the independent route. If its
   terminal has returned but no selector port exists, schedule owner retry
   rather than waiting on a WRITE descriptor that no longer exists. *)
Definition fall_through funded group small posted : bool :=
  funded && group && small && negb posted.
Definition waits_for_fd (s : stage) (barrier : bool) :=
  match s with
  | Sent => true
  | Held true => barrier
  | _ => false
  end.
Theorem no_second_post funded group small :
  fall_through funded group small true = false.
Proof. destruct funded, group, small; reflexivity. Qed.
Theorem returned_without_barrier_uses_owner_retry :
  waits_for_fd (Held true) false = false.
Proof. reflexivity. Qed.
