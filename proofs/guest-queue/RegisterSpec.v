(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Lists.List.
From TideGuest Require Import RegisterStep.
Open Scope string_scope.

(* Trusted surface printer for the finite row/edit vocabulary. Evaluate the
   exact proved table; never regenerate a second table in Rust or Python. *)
Definition tag_text p := match p with PUnbound=>"0" | PReady=>"1" | PServing=>"2" | PDraining=>"3" | PQuiet=>"4" end.
Definition cmd_text v := match v with CBind=>"0" | CAdmit=>"1" | CTouch=>"2" | CFinish=>"3" | CStop=>"4" | CAck=>"5" end.
Definition guard_text g := match g with
| Always => "true" | EpochRoom => "old(self).epoch < old(self).limit"
| RequestRoom => "old(self).serial < old(self).limit && t.head < old(self).slots"
| CurrentTicket => "t.epoch == old(self).epoch && t.serial == old(self).serial && t.head == old(self).head" end.
Definition counter_text op (v:string) := match op with
| Hold=>v ++ " as int" | Clear=>"0" | Increment=>"(" ++ v ++ " as int + 1)" end.
Definition effect_text u :=
  "final(self).epoch as int == " ++ counter_text (edit_epoch u) "old(self).epoch" ++
  " && final(self).serial as int == " ++ counter_text (edit_serial u) "old(self).serial" ++
  " && final(self).phase == " ++ (match edit_phase u with Some p=>tag_text p | None=>"old(self).phase" end) ++
  " && final(self).head == " ++ (match edit_head u with InputHead=>"t.head" | KeepHead=>"old(self).head" | ClearHead=>"0" end) ++
  " && ret == " ++ match edit_reply u with Reject=>"RawReply::Denied" | Accept=>"RawReply::Accepted" |
   Issue=>"RawReply::Issued(RawTicket { epoch: final(self).epoch, serial: final(self).serial, head: final(self).head })" end.
Fixpoint print_rows rows := match rows with
| nil => effect_text no_edit
| cons r rest => "if old(self).phase == " ++ tag_text (from_tag r) ++ " && op == " ++ cmd_text (cmd r) ++ " && " ++
 guard_text (guard_test r) ++ " { " ++ effect_text (update r) ++ " } else { " ++ print_rows rest ++ " }" end.
Definition post := "final(self).limit == old(self).limit && final(self).slots == old(self).slots && (" ++ print_rows rules ++ ")".
Set Printing Width 20000.
Redirect "register-rule" Eval vm_compute in post.
