(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
From TideGuest Require Import TicketGuard.
Open Scope string_scope.
Set Printing Width 1000.
Redirect "ticket-rule" Eval vm_compute in (render guard).
