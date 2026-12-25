-- 0121 (#151): a card only the user in person may answer.
--
-- A controller answers an open card like the user does, whatever the card
-- asks. `user_only_reason` is one line of the asker's that says why this card
-- is not for a controller: its answer is refused, and in the window a scripted
-- click answers nothing on it. A controller's note beside the card stays
-- possible. NULL means what every card meant until now, also for each row
-- that exists when this runs.
ALTER TABLE session_tray ADD COLUMN user_only_reason TEXT;
