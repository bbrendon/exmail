"""Live comparison: working hours in GetUserAvailability and the WorkHours user configuration.

reatest2 gets working hours through Set-MailboxCalendarConfiguration (Mon/Tue/Thu 09:00-17:30, W. Europe Standard Time);
reatest1 reads them with GetUserAvailability (the `WorkingHours` element of the FreeBusyView, with the zone's
transitions as StandardTime/DaylightTime) and reatest2 reads the `WorkHours` configuration of the Calendar folder
(its XmlData is the stored working hours document). The configuration is deleted at the end (DeleteUserConfiguration),
which leaves the mailbox without working hours, as it was: GetUserAvailability then has no `WorkingHours` element.
"""
import base64
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cal_freebusy as fb  # noqa: E402
from cal_lab import Lab  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
GET = '<m:GetUserConfiguration><m:UserConfigurationName Name="WorkHours"><t:DistinguishedFolderId Id="calendar"/></m:UserConfigurationName><m:UserConfigurationProperties>All</m:UserConfigurationProperties></m:GetUserConfiguration>'
DEL = GET.replace("GetUserConfiguration", "DeleteUserConfiguration").replace("<m:UserConfigurationProperties>All</m:UserConfigurationProperties>", "")


def main():
    one, two = Lab("reatest1"), Lab("reatest2")
    one.smtp = two.smtp
    ps = 'Set-MailboxCalendarConfiguration reatest2 -WorkDays Monday,Tuesday,Thursday -WorkingHoursStartTime 09:00:00 -WorkingHoursEndTime 17:30:00 -WorkingHoursTimeZone "W. Europe Standard Time"'
    subprocess.run([os.path.join(ROOT, "scripts/lab-exch.sh"), ps], check=True, capture_output=True)
    try:
        x = fb.availability(one, 30)
        print(x[x.find("<WorkingHours"):x.find("</WorkingHours>") + 15])
        y = two.call(GET)
        print(base64.b64decode(re.search(r"<t:XmlData>(.*?)</t:XmlData>", y).group(1)).decode())
    finally:
        print(re.search(r"ResponseCode>(\w+)<", two.call(DEL)).group(1))
    print("WorkingHours after delete:", "<WorkingHours" in fb.availability(one, 30))


if __name__ == "__main__":
    main()
