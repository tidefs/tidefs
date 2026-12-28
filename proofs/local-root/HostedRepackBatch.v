(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One admitted port carries every read and copy. A clean no-send retries
   the same sequence; a terminal advances it without reopening admission. *)
Inductive port := Free | Leased (seq : nat) | InFlight (seq : nat) | Revoked.
Definition reserve s := match s with Free => Leased 1 | _ => s end.
Definition issue s (sent : bool) :=
  match s with Leased n => if sent then InFlight n else s | _ => s end.
Definition complete s (exact : bool) :=
  match s with InFlight n => if exact then Leased (S n) else Revoked | _ => Revoked end.
Theorem no_send_keeps_current_lease n : issue (Leased n) false = Leased n.
Proof. reflexivity. Qed.
Theorem next_copy_cannot_be_intercepted n :
  reserve (complete (issue (Leased n) true) true) = Leased (S n).
Proof. reflexivity. Qed.
Theorem uncertain_never_yields_another_copy n : complete (InFlight n) false = Revoked.
Proof. reflexivity. Qed.

(* The first choice needs the original live cut after prepared controls.
   Once attempted, a loss is not a clean retry. Adopt only after the mate
   and the final authority sample; cold replay owns any fenced outcome. *)
Inductive phase := Prepared | Choosing | Chosen | Fenced.
Definition begin_choice s (live : bool) :=
  match s with Prepared => if live then Choosing else Fenced | _ => Fenced end.
Definition finish_choice s (mate live : bool) :=
  match s with Choosing => if mate && live then Chosen else Fenced | _ => Fenced end.
Theorem revoked_cannot_start : begin_choice Prepared false = Fenced.
Proof. reflexivity. Qed.
Theorem lost_between_choices_cannot_adopt mate : finish_choice Choosing mate false = Fenced.
Proof. destruct mate; reflexivity. Qed.
Theorem no_adopt_without_the_mate live : finish_choice Choosing false live = Fenced.
Proof. reflexivity. Qed.
